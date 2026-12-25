(() => {
  const M = (globalThis.KrillMobile ||= {});
  M.screens ||= {};

  const quickText = (text) =>
    String(text ?? "")
      .replace(/\r\n?/g, "\n")
      .replace(/[\x00-\x08\x0b-\x1f\x7f]/g, "")
      .replace(/^\n+|\n+$/g, "");
  const normalizeCommands = (commands) =>
    (Array.isArray(commands) ? commands : [])
      .filter(
        (c) => c && typeof c.name === "string" && typeof c.text === "string",
      )
      .map((c) => ({
        name: c.name.trim(),
        text: quickText(c.text),
        ...(c.plugin_key
          ? {
              plugin_key: String(c.plugin_key),
              plugin_name: String(c.plugin_name || c.plugin_key),
              read_only: true,
            }
          : {}),
      }))
      .filter((c) => c.name && c.text);
  const commandScope = (ctx) => ctx.sessionKey?.("quickCommands"),
    snapshotHost = (s) =>
      s?.host === undefined
        ? null
        : typeof s.host === "string"
          ? s.host
          : JSON.stringify(s.host);
  const commandOwner = (ctx) => ({
    scope: commandScope(ctx),
    transport: ctx.transport,
    hash: globalThis.location?.hash,
    snapshot: ctx.state.snapshot,
    host: snapshotHost(ctx.state.snapshot),
  });
  const ownsCommands = (ctx, owner) =>
    !ctx.signal?.aborted &&
    owner.scope === commandScope(ctx) &&
    owner.transport === ctx.transport &&
    owner.hash === globalThis.location?.hash &&
    (owner.host !== null
      ? owner.host === snapshotHost(ctx.state.snapshot)
      : owner.scope !== undefined ||
        !owner.snapshot ||
        owner.snapshot === ctx.state.snapshot);
  function sameCommandList(a, b) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length)
      return false;
    for (let i = 0; i < a.length; i++) {
      if (
        a[i]?.name !== b[i]?.name ||
        a[i]?.text !== b[i]?.text ||
        a[i]?.plugin_key !== b[i]?.plugin_key ||
        a[i]?.plugin_name !== b[i]?.plugin_name ||
        a[i]?.read_only !== b[i]?.read_only
      )
        return false;
    }
    return true;
  }
  function cacheCommands(ctx, commands, persist = false) {
    const next = normalizeCommands(commands),
      scope = commandScope(ctx);
    ctx.state.preferences ||= {};
    const prev =
      scope === undefined
        ? ctx.state.preferences.quickCommands
        : (ctx.state.preferences.quickCommandsByScope?.[scope] ??
            ctx.state.preferences.quickCommandsByHost?.[scope]);
    if (!persist && sameCommandList(prev, next) && sameCommandList(ctx.state.preferences.quickCommands, next))
      return prev;
    const patch =
      scope === undefined
        ? { quickCommands: next }
        : {
            quickCommands: next,
            quickCommandsByScope: {
              ...ctx.state.preferences.quickCommandsByScope,
              [scope]: next,
            },
            quickCommandsByHost: {
              ...ctx.state.preferences.quickCommandsByHost,
              [scope]: next,
            },
          };
    Object.assign(ctx.state.preferences, patch);
    if (persist) ctx.savePreferences?.(patch);
    return next;
  }
  const dirtyCommandScopes = new Map();
  function readCommands(ctx) {
    const scopeKey = commandScope(ctx) ?? "";
    if (dirtyCommandScopes.has(scopeKey)) {
      const next = dirtyCommandScopes.get(scopeKey);
      if (ctx.state.snapshot) ctx.state.snapshot.quick_commands = next;
      return next;
    }
    const commands = ctx.state.snapshot?.quick_commands,
      scope = commandScope(ctx);
    return Array.isArray(commands)
      ? cacheCommands(ctx, commands, false)
      : normalizeCommands(
          scope === undefined
            ? ctx.state.preferences?.quickCommands
            : (ctx.state.preferences?.quickCommandsByScope?.[scope] ??
                ctx.state.preferences?.quickCommandsByHost?.[scope]),
        );
  }
  async function saveCommands(ctx, commands) {
    const owner = commandOwner(ctx);
    if (!ownsCommands(ctx, owner)) return;
    const next = cacheCommands(ctx, commands, true),
      userOnly = next
        .filter((c) => !c.plugin_key && !c.read_only)
        .map(({ name, text }) => ({ name, text })),
      scopeKey = commandScope(ctx) ?? "";
    if (ctx.state.snapshot) ctx.state.snapshot.quick_commands = next;
    try {
      const res = await ctx.rpc({
        action: "save_quick_commands",
        commands: userOnly,
      });
      if (ownsCommands(ctx, owner)) {
        dirtyCommandScopes.delete(scopeKey);
        if (Array.isArray(res?.quick_commands)) {
          const saved = cacheCommands(ctx, res.quick_commands, true);
          if (ctx.state.snapshot) ctx.state.snapshot.quick_commands = saved;
        }
      }
    } catch {
      if (ownsCommands(ctx, owner)) {
        dirtyCommandScopes.set(scopeKey, next);
        ctx.error?.(
          Error(
            (ctx.t || ((s) => s))(
              "Saved on this phone. Could not sync quick actions to desktop. Reconnect and save again.",
            ),
          ),
        );
      }
    }
  }
  const invocation = (text) => quickText(text).trim();
  function commandEditor(root, ctx, onInsert) {
    const { el, button } = ctx,
      t = ctx.t || ((s) => s),
      owner = commandOwner(ctx);
    let busy = false,
      revision = 0,
      refresh = () => {},
      browseButton;
    const current = () =>
      ownsCommands(ctx, owner) && root.isConnected !== false;
    const disable = (node) => {
      for (const tag of ["button", "input", "textarea", "select"])
        for (const control of node.querySelectorAll?.(tag) || [])
          control.disabled = true;
    };
    const action = (label, fn, cls = "ghost small") => {
      const b = button(
        label,
        (e) => {
          e?.stopPropagation?.();
          if (current()) return fn();
        },
        cls,
      );
      b.type = "button";
      return b;
    };
    const listStamp = () =>
      JSON.stringify([
        readCommands(ctx),
        ctx.state.snapshot?.capabilities?.command_catalog === true,
      ]);
    function draw() {
      if (!current()) return;
      const stamp = listStamp();
      refresh = () => {
        if (stamp !== listStamp()) draw();
      };
      revision++;
      disable(root);
      root.replaceChildren();
      const head = el("div", undefined, "quick-actions-header");
      head.append(action(`+ ${t("Add")}`, () => edit(-1)));
      if (ctx.state.snapshot?.capabilities?.command_catalog === true) {
        browseButton = action(t("Find installed skills"), browse);
        head.append(browseButton);
      }
      if (onInsert) head.append(action(t("Close"), () => ctx.closeSheet()));
      root.append(head);
      const commands = readCommands(ctx),
        list = el("div", undefined, "quick-actions-list");
      root.append(list);
      if (!commands.length) {
        list.append(
          el(
            "p",
            t(
              "No quick actions yet. Save skills like /krill-orchestration, shell commands, or prompts to insert without pressing Enter.",
            ),
            "muted",
          ),
          action(`+ ${t("Add quick action")}`, () => edit(-1), "secondary"),
        );
      }
      commands.forEach((cmd, index) => {
        const isPlugin = !!(cmd.plugin_key || cmd.read_only),
          row = el("div", undefined, "quick-action-card"),
          copy = onInsert
            ? action("", () => onInsert(cmd.text), "quick-action-insert")
            : el("div", undefined, "quick-action-insert");
        if (onInsert) copy.setAttribute("aria-label", cmd.name);
        const titleEl = el("strong", cmd.name);
        if (isPlugin) {
          titleEl.append(
            el("small", ` [${cmd.plugin_name || t("Plugin")}]`, "muted"),
          );
        }
        copy.append(
          titleEl,
          el("pre", cmd.text, "quick-action-preview"),
        );
        if (isPlugin) {
          row.append(copy);
          list.append(row);
          return;
        }
        const controls = el("div", undefined, "quick-action-controls");
        if (commands.length > 1)
          for (const [step, glyph, label] of [
            [-1, "↑", "Move up"],
            [1, "↓", "Move down"],
          ]) {
            const b = action(glyph, async () => {
              if (busy) return;
              busy = true;
              try {
                const reordered = readCommands(ctx).slice(),
                  next = index + step;
                [reordered[index], reordered[next]] = [
                  reordered[next],
                  reordered[index],
                ];
                await saveCommands(ctx, reordered);
                if (!ctx.signal?.aborted) draw();
              } finally {
                busy = false;
              }
            });
            b.setAttribute("aria-label", t(label));
            b.disabled = step < 0 ? index === 0 : index === commands.length - 1;
            controls.append(b);
          }
        controls.append(
          action(t("Edit"), () => edit(index)),
          action(
            t("Delete"),
            async () => {
              if (busy) return;
              busy = true;
              try {
                await saveCommands(
                  ctx,
                  readCommands(ctx).filter((_, i) => i !== index),
                );
                if (!ctx.signal?.aborted) draw();
              } finally {
                busy = false;
              }
            },
            "ghost small danger",
          ),
        );
        row.append(copy, controls);
        list.append(row);
      });
    }
    function closePicker() {
      draw();
      browseButton?.focus?.();
    }
    function browse() {
      const token = ++revision,
        cache = new Map();
      let selected = ctx.commandSession?.()?.id || null,
        items = [],
        result,
        serial = 0,
        contextKey,
        select,
        optionsStamp,
        renderStamp;
      root.replaceChildren();
      const picker = el("div", undefined, "quick-catalog"),
        head = el("div", undefined, "quick-actions-header"),
        search = el("input", undefined, "quick-catalog-search"),
        status = el("p", undefined, "muted quick-catalog-status"),
        results = el("div", undefined, "quick-actions-list");
      head.append(
        el("strong", t("Installed skills and commands")),
        action(t("Back"), closePicker),
      );
      search.type = "search";
      search.placeholder = t("Search skills and commands");
      search.setAttribute("aria-label", t("Search skills and commands"));
      status.setAttribute("role", "status");
      status.setAttribute("aria-live", "polite");
      picker.append(head);
      root.append(picker);
      if (!ctx.commandSession) {
        const label = el("label", t("Session for installed skills"));
        select = el("select");
        select.setAttribute("aria-label", t("Session for installed skills"));
        select.addEventListener(
          "change",
          () => {
            if (!valid()) return;
            selected = Number(select.value) || null;
            load();
          },
          { signal: ctx.signal },
        );
        label.append(select);
        picker.append(label);
      }
      picker.append(search, status, results);
      search.addEventListener("input", render, { signal: ctx.signal });
      picker.addEventListener(
        "keydown",
        (event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            closePicker();
          }
        },
        { signal: ctx.signal },
      );
      search.focus?.({ preventScroll: true });
      const identity = () => {
        const target = ctx.state.sessions.get(selected);
        if (
          !live(target) ||
          (ctx.commandSession && ctx.commandSession()?.id !== selected)
        )
          return null;
        return JSON.stringify([
          ctx.sessionKey?.(selected) ?? selected,
          target.agent,
          target.foreground,
          target.cwd,
          target.groupKey,
          target.account_id,
          target.provider,
          target.profile_id,
          target.account,
          target.command_context,
        ]);
      };
      const valid = () => current() && token === revision;
      const same = () =>
        valid() &&
        contextKey !== null &&
        contextKey === identity() &&
        !ctx.state.cached &&
        ctx.state.connection?.phase === "ready" &&
        ctx.state.snapshot?.capabilities?.command_catalog === true;
      function syncSessions() {
        if (!select) return;
        const options = [...ctx.state.sessions.values()]
            .filter(live)
            .map((session) => [
              String(session.id),
              `${ctx.state.groups.get(session.groupKey)?.label || t("Workspace")} · ${cleanTitle(session.title) || M.agentName?.(sessionAgent(session)) || t("Terminal")} #${session.id}`,
            ]),
          stamp = JSON.stringify(options);
        if (stamp === optionsStamp) return;
        optionsStamp = stamp;
        const existing = new Map(
          [...select.children].map((option) => [option.value, option]),
        );
        let before = null;
        for (const [value, label] of [
          ["", t("Choose a session")],
          ...options,
        ].reverse()) {
          const option = existing.get(value) || el("option");
          existing.delete(value);
          option.value = value;
          if (option.textContent !== label) option.textContent = label;
          if (option.parentElement !== select || option.nextSibling !== before)
            select.insertBefore(option, before);
          before = option;
        }
        for (const option of existing.values()) option.remove();
        select.value = options.some(([id]) => id === String(selected))
          ? String(selected)
          : "";
      }
      function render() {
        if (!valid()) return;
        const stamp = JSON.stringify([
          selected,
          same(),
          result,
          search.value,
          readCommands(ctx),
          busy,
          [...ctx.state.sessions.values()].some(live),
        ]);
        if (stamp === renderStamp) return;
        renderStamp = stamp;
        disable(results);
        results.replaceChildren();
        if (!selected) {
          status.textContent = t(
            [...ctx.state.sessions.values()].some(live)
              ? "Choose a session to see its installed skills and commands."
              : "No live sessions. Open a session to find installed skills.",
          );
          return;
        }
        if (!same()) {
          status.textContent = t(
            "Session context changed. Reopen installed skills.",
          );
          return;
        }
        if (!result) return;
        if (result.error) {
          status.textContent = t(
            "Could not load installed skills. Reopen to try again.",
          );
          return;
        }
        if (result.supported === false) {
          status.textContent = t(
            "Installed skills are unavailable for this agent.",
          );
          return;
        }
        const query = search.value?.trim().toLocaleLowerCase() || "",
          matches = items.filter((item) =>
            [item.name, item.description, item.text].some((value) =>
              value.toLocaleLowerCase().includes(query),
            ),
          ),
          saved = new Set(readCommands(ctx).map((cmd) => invocation(cmd.text)));
        status.textContent = t(
          items.length
            ? matches.length
              ? result.truncated
                ? "Showing a limited list of installed skills."
                : "Add a skill to your saved quick actions."
              : "No skills or commands match your search."
            : "No installed skills or commands found.",
        );
        for (const item of matches) {
          const request = serial,
            row = el("div", undefined, "quick-action-card"),
            copy = el("div", undefined, "quick-action-insert"),
            added = saved.has(invocation(item.text));
          copy.append(
            el("strong", item.name),
            el("pre", item.text, "quick-action-preview"),
          );
          if (item.description) copy.append(el("p", item.description, "muted"));
          const add = action(
            t(added ? "Already saved" : "Add to quick actions"),
            async () => {
              if (busy || request !== serial || !same()) return;
              const commands = readCommands(ctx);
              if (
                commands.some(
                  (cmd) => invocation(cmd.text) === invocation(item.text),
                )
              ) {
                render();
                return;
              }
              busy = true;
              add.disabled = true;
              try {
                await saveCommands(ctx, [
                  ...commands,
                  { name: item.name, text: item.text },
                ]);
              } finally {
                busy = false;
                if (same()) render();
              }
            },
            "ghost small",
          );
          add.disabled = added || busy;
          row.append(copy, add);
          results.append(row);
        }
      }
      async function load() {
        const request = ++serial;
        items = [];
        result = null;
        renderStamp = undefined;
        contextKey = identity();
        status.textContent = "";
        disable(results);
        results.replaceChildren();
        if (!selected) {
          render();
          return;
        }
        if (!same()) {
          render();
          return;
        }
        const key = contextKey,
          sessionId = selected;
        const timer = setTimeout(() => {
          if (request === serial && same() && !result)
            status.textContent = t("Loading installed skills…");
        }, 1000);
        let pending;
        try {
          pending = cache.get(key);
          if (!pending) {
            pending = Promise.resolve(
              ctx.rpc({ action: "command_catalog", session: sessionId }),
            );
            cache.set(key, pending);
          }
          const data = await pending;
          if (!(data?.supported !== false && data?.items?.length) && cache.get(key) === pending) cache.delete(key);
          if (request !== serial || !same()) {
            if (valid() && request === serial) render();
            return;
          }
          result = data || {};
          const seen = new Set();
          items = (Array.isArray(result.items) ? result.items : [])
            .filter(
              (item) =>
                item &&
                typeof item.name === "string" &&
                typeof item.text === "string",
            )
            .map((item) => ({
              name: item.name.trim(),
              text: quickText(item.text),
              description:
                typeof item.description === "string" ? item.description : "",
            }))
            .filter((item) => {
              const key = invocation(item.text);
              if (!item.name || !key || seen.has(key)) return false;
              seen.add(key);
              return true;
            });
          render();
        } catch {
          if (pending && cache.get(key) === pending) cache.delete(key);
          if (request === serial && same()) {
            result = { error: true };
            render();
          }
        } finally {
          clearTimeout(timer);
        }
      }
      refresh = () => {
        syncSessions();
        if (selected && !same() && contextKey !== null) {
          serial++;
          contextKey = null;
          items = [];
          result = null;
          cache.clear();
        }
        render();
      };
      syncSessions();
      load();
    }
    function edit(index) {
      const commands = readCommands(ctx),
        cmd = commands[index];
      refresh = () => {};
      revision++;
      root.replaceChildren();
      const form = el("form", undefined, "quick-action-form"),
        nameLabel = el("label", t("Name")),
        name = el("input"),
        textLabel = el("label", t("Skill, command, or prompt")),
        text = el("textarea");
      name.type = "text";
      name.required = true;
      name.value = cmd?.name || "";
      name.placeholder = t("Orchestrate");
      name.setAttribute("aria-label", t("Name"));
      text.required = true;
      text.rows = 4;
      text.value = cmd?.text || "";
      text.placeholder = "/krill-orchestration ";
      text.setAttribute("aria-label", t("Skill, command, or prompt"));
      nameLabel.append(name);
      textLabel.append(text);
      const controls = el("div", undefined, "quick-action-form-controls"),
        save = action(t("Save"), submit, "primary"),
        cancel = action(t("Cancel"), draw);
      controls.append(save, cancel);
      if (cmd)
        controls.append(
          action(
            t("Delete"),
            async () => {
              if (busy) return;
              busy = true;
              try {
                await saveCommands(
                  ctx,
                  commands.filter((_, i) => i !== index),
                );
                draw();
              } finally {
                busy = false;
              }
            },
            "ghost danger",
          ),
        );
      const clearValidity = () => {
        name.setCustomValidity?.("");
        text.setCustomValidity?.("");
      };
      name.addEventListener("input", clearValidity, { signal: ctx.signal });
      text.addEventListener("input", clearValidity, { signal: ctx.signal });
      async function submit() {
        if (!current() || busy) return;
        const n = name.value.trim(),
          v = quickText(text.value);
        name.setCustomValidity?.(n || !name.value ? "" : t("Name"));
        text.setCustomValidity?.(v || !text.value ? "" : t("Skill, command, or prompt"));
        if (!n || !v) {
          form.reportValidity?.();
          (n ? text : name).focus?.({ preventScroll: true });
          return;
        }
        busy = true;
        save.disabled = true;
        try {
          const next = commands.slice(),
            value = { name: n, text: v };
          if (cmd) next[index] = value;
          else next.push(value);
          await saveCommands(ctx, next);
          draw();
        } finally {
          busy = false;
          save.disabled = false;
        }
      }
      form.addEventListener(
        "submit",
        (event) => {
          event.preventDefault();
          submit();
        },
        { signal: ctx.signal },
      );
      form.append(
        nameLabel,
        textLabel,
        el(
          "p",
          t(
            "Inserted into the active terminal or chat input without pressing Enter.",
          ),
          "muted",
        ),
        controls,
      );
      root.append(form);
      name.focus?.({ preventScroll: true });
    }
    draw();
    return {
      update: () => {
        if (current()) refresh();
        else {
          revision++;
          disable(root);
        }
      },
    };
  }
  M.quickCommands = {
    read: readCommands,
    save: saveCommands,
    mount: commandEditor,
  };
  const sessionView = (preferences, key, chatAvailable) => {
    const mode = Object.hasOwn(preferences?.sessionViewModes || {}, key)
      ? preferences.sessionViewModes[key]
      : preferences?.defaultSessionView;
    return chatAvailable && mode === "chat" ? "chat" : "term";
  };
  M.sessionView = sessionView;
  const agentKey = (a) => M.agentKey ? M.agentKey(a) : String(a || "").trim(),
    agentName = (a) => M.agentName ? M.agentName(a) : agentKey(a),
    cleanTitle = (title) => M.cleanTitle ? M.cleanTitle(title) : String(title || "").trim(),
    sessionAgent = (s) => M.sessionAgent ? M.sessionAgent(s) : agentKey(s?.agent);

  const revealTabInScroll = (scroll, tab) => {
      if (!tab?.getBoundingClientRect || !scroll?.getBoundingClientRect) return;
      const a = tab.getBoundingClientRect(),
        b = scroll.getBoundingClientRect();
      if (a.left < b.left) scroll.scrollLeft += a.left - b.left;
      else if (a.right > b.right) scroll.scrollLeft += a.right - b.right;
    },
    clampHeading = (text, max = 64) => {
      const s = String(text || "").replace(/\s+/g, " ").trim();
      return s.length > max ? `${s.slice(0, max - 1).trimEnd()}…` : s;
    };

  function pendingSession(root, ctx) {
    const { el, button, go, state, route } = ctx,
      t = ctx.t || ((s) => s),
      job = ctx.creating?.(),
      group = state.groups.get(route.groupKey) || job?.group;
    if (!job || !group || job.group.key !== route.groupKey) {
      go(ctx.groupRoute(group), true);
      return {};
    }
    const screen = el("section", undefined, "session screen pending-session"),
      header = ctx.header(group.label, "/host/local", () =>
        ctx.backTo("/host/local"),
      ),
      summary = el("small", undefined, "session-summary"),
      liveDot = el("span", undefined, "live-dot"),
      summaryText = el("span", "\u00a0"),
      tabs = el("nav", undefined, "session-tabs"),
      scroll = el("div", undefined, "tab-scroll"),
      add = button(t("Create Tab"), () => {}, "tab-add", "plus"),
      panels = el("div", undefined, "session-panels"),
      pane = el("section", undefined, "terminal-pane primary-pane"),
      mount = el("div", undefined, "terminal-mount");
    liveDot.dataset.live = "false";
    summary.append(liveDot, summaryText);
    header.querySelector("h1").parentElement.append(summary);

    const pendingMode =
      job.viewMode === "chat" && M.chat?.mount
        ? "chat"
        : job.viewMode === "term"
          ? "term"
          : sessionView(state.preferences, "new", Boolean(M.chat?.mount));
    const pendingGitBtn = button(
      t("Source Control"),
      () => {},
      "icon-button session-git-btn",
      "git",
    );
    pendingGitBtn.hidden = !group.sessions?.some(
      (s) => s.branch !== null && s.branch !== undefined,
    );
    for (const node of [
      button(
        t(pendingMode === "chat" ? "Term" : "Chat"),
        () => {},
        "ghost small mode-toggle",
      ),
      pendingGitBtn,
      button(t("Terminal actions"), () => {}, "icon-button", "more"),
    ]) {
      node.disabled = true;
      header.append(node);
    }
    const split = button(
      t("Split terminal"),
      () => {},
      "ghost small split-toggle",
    );
    split.disabled = true;
    split.hidden = !globalThis.matchMedia?.("(min-width:1000px)")?.matches;
    header.insertBefore(
      split,
      header.lastElementChild || header.children[header.children.length - 1],
    );
    tabs.setAttribute("aria-label", t("Terminals"));
    scroll.setAttribute("role", "tablist");
    const pendingCount = group.sessions.filter(live).length + 1,
      pendingCountBtn = button("", () => {}, "tab-count-btn");
    pendingCountBtn.disabled = true;
    pendingCountBtn.setAttribute(
      "aria-label",
      t("Tabs ({0})", pendingCount),
    );
    pendingCountBtn.append(
      el("span", pendingCount > 99 ? "99+" : String(pendingCount), "tab-count-box"),
    );
    tabs.append(scroll, pendingCountBtn);
    if (state.snapshot?.capabilities?.session_create) {
      add.disabled = true;
      tabs.append(add);
    }
    const tab = (status, label, agent, selected, action) => {
      const node = button("", action, "session-tab");
      node.tabIndex = selected ? 0 : -1;
      node.setAttribute("role", "tab");
      node.setAttribute("aria-selected", String(selected));
      node.setAttribute("aria-label", label);
      const dot = ctx.dot(status);
      dot.setAttribute("aria-label", t(status));
      node.append(dot, M.agentIcon(agent, ctx), el("span", label, "tab-label"));
      return node;
    };

    const seen = new Map(),
      named = (base) => {
        const n = (seen.get(base) || 0) + 1;
        seen.set(base, n);
        return n > 1 ? `${base} ${n}` : base;
      };
    for (const s of group.sessions.filter(live))
      scroll.append(
        tab(
          s.exited ? "Exited" : s.state || "Unknown",
          named(
            cleanTitle(s.title) ||
              state.titles?.get(s.id) ||
              agentName(sessionAgent(s)) ||
              t("Shell"),
          ),
          sessionAgent(s),
          false,
          () => go(ctx.groupRoute(group, s.id)),
        ),
      );
    const fresh = tab(
      "Unknown",
      named(job.agent ? agentName(job.agent) : t("Shell")),
      job.agent,
      true,
      () => {},
    );
    scroll.append(fresh);
    if (pendingMode === "chat") {
      const chatView = el("div", undefined, "chat-view pending-chat"),
        feed = el("div", undefined, "chat-feed"),
        empty = el("div", undefined, "chat-empty"),
        composer = el("footer", undefined, "chat-composer"),
        box = el("div", undefined, "chat-composer-box"),
        input = el("textarea", undefined, "chat-input"),
        statusRow = el("div", undefined, "chat-status-row"),
        leading = el("div", undefined, "composer-leading"),
        attachBtn = button(
          t("Photo"),
          () => {},
          "icon-button composer-icon",
          "plus",
        ),
        modelBtn = el("button", t("Model"), "composer-pill"),
        sendBtn = el("button", undefined, "primary composer-send");
      empty.append(el("p", t("Start a conversation"), "muted"));
      feed.append(empty);
      input.disabled = true;
      input.rows = 1;
      input.placeholder = job.agent
        ? t("Message {0}", agentName(job.agent)).replace(
            "{0}",
            agentName(job.agent),
          )
        : t("Connecting…");
      attachBtn.disabled = true;
      modelBtn.type = "button";
      modelBtn.disabled = true;
      sendBtn.type = "button";
      sendBtn.disabled = true;
      sendBtn.append(ctx.icon("arrowUp"));
      composer.setAttribute("aria-hidden", "true");
      leading.append(attachBtn, modelBtn);
      statusRow.append(leading, sendBtn);
      box.append(input, statusRow);
      composer.append(box);
      chatView.append(feed, composer);
      pane.append(chatView);
    } else {
      const frame = el("div", undefined, "terminal-frame"),
        dock = el("footer", undefined, "command-dock"),
        accessory = el("div", undefined, "accessory-row pending-accessory");
      dock.setAttribute("aria-hidden", "true");
      dock.append(accessory);
      if (state.preferences?.inputMode === "buffered")
        dock.append(el("div", undefined, "input-row pending-buffered"));
      mount.append(frame, dock);
      pane.append(mount);
    }
    panels.append(pane);
    screen.append(header, tabs, panels);
    root.append(screen);
    revealTabInScroll(scroll, fresh);
    const timer = setTimeout(() => {
      summaryText.textContent = t("Connecting…");
    }, 1000);
    return {
      update() {
        if (!ctx.creating?.())
          go(ctx.groupRoute(state.groups.get(route.groupKey) || group), true);
      },
      cleanup() {
        clearTimeout(timer);
      },
    };
  }
  const live = (s) => !!s && !s.exited && s.state !== "Exited",
    groupTarget = (g, ctx, state) => {
      if (!g) return "/host/local";
      const next = g.sessions.find((s) => live(state.sessions.get(s.id)));
      return ctx.groupRoute(next ? g : { ...g, sessions: [] }, next?.id);
    };
  function openNewSessionSheet(ctx, t, onCreate, description) {
    const { el, button, state } = ctx,
      mark = (agent) =>
        M.agentIcon ? M.agentIcon(agent, ctx) : ctx.icon("terminal");
    // 고르는 동안 터미널 소켓 핸드셰이크를 끝내 둔다. 안 쓰면 다음 터미널이 가져간다.
    ctx.transport?.prewarmTerminal?.();
    const agents =
      state.snapshot?.agents ||
      ["claude", "codex"].map((id) => ({ id, name: agentName(id) }));
    let pickedMode =
      state.preferences?.defaultSessionView === "chat" ? "chat" : "term";
    ctx.sheet(t("New session"), [], description, (body) => {
      const modeBar = el("div", undefined, "segmented new-tab-mode");
      modeBar.setAttribute("role", "group");
      modeBar.setAttribute("aria-label", t("Mode"));
      const modeButtons = [
          ["chat", "Chat"],
          ["term", "Term"],
        ].map(([mode, label]) => {
          const b = button(
            t(label),
            () => {
              pickedMode = mode;
              syncModes();
            },
            "segment",
          );
          b.dataset.mode = mode;
          return b;
        }),
        syncModes = () => {
          for (const b of modeButtons)
            b.setAttribute("aria-pressed", String(b.dataset.mode === pickedMode));
        };
      syncModes();
      modeBar.append(...modeButtons);
      body.append(modeBar);
      if (agents.length) {
        const grid = el("div", undefined, "new-tab-grid");
        for (const a of agents) {
          const label = a.name || agentName(a.id),
            b = button(
              "",
              async () => {
                (state.ui ||= {}).newTabMode = pickedMode;
                ctx.closeSheet();
                await onCreate(a.id);
              },
              "new-tab-tile",
            );
          b.dataset.agent = a.id;
          b.setAttribute("aria-label", label);
          b.append(mark(a.id), el("span", label, "new-tab-tile-label"));
          grid.append(b);
        }
        body.append(grid);
      }
      const termGroup = el("div", undefined, "sheet-group new-tab-terminal-group"),
        termBtn = button(
          t("Terminal"),
          async () => {
            (state.ui ||= {}).newTabMode = "term";
            ctx.closeSheet();
            await onCreate("");
          },
          "sheet-action provider new-tab-terminal",
        );
      termBtn.prepend(mark(""));
      termGroup.append(termBtn);
      body.append(termGroup);
    });
  }
  function emptyGroup(root, ctx, initialGroup) {
    const { el, button, go, state, route } = ctx,
      t = (s, ...v) =>
        v.reduce(
          (out, value, i) => out.replaceAll(`{${i}}`, String(value)),
          ctx.t?.(s, ...v) ?? s,
        );
    let group = initialGroup;
    const screen = el("section", undefined, "session screen session-empty-screen"),
      header = ctx.header(group.label, "/projects", () =>
        ctx.backTo ? ctx.backTo("/projects") : go("/projects"),
      ),
      title = header.querySelector("h1"),
      openPicker = () =>
        openNewSessionSheet(
          ctx,
          t,
          (agent) =>
            ctx.createSession(group, agent, {
              action: "create_terminal",
              workspace: group.key,
              ...(agent ? { agent } : {}),
            }),
          group.label,
        ),
      body = el("div", undefined, "screen-fallback session-empty"),
      copy = el("p", "", "muted"),
      cta = button(t("New session"), openPicker, "primary");
    body.append(copy, cta);
    screen.append(header, body);
    root.append(screen);
    function draw() {
      group = state.groups.get(route.groupKey);
      if (!group) {
        go("/host/local", true);
        return;
      }
      const next = group.sessions.find((s) => live(state.sessions.get(s.id)));
      if (next) {
        go(ctx.groupRoute(group, next.id), true);
        return;
      }
      title.textContent = group.label;
      copy.textContent = t("No open terminals in {0}", group.label);
      const hasCap = Boolean(state.snapshot?.capabilities?.workspace_create),
        disabled = state.connection.phase !== "ready" || !!state.cached;
      cta.hidden = !hasCap;
      cta.disabled = disabled;
    }
    draw();
    return { update: draw };
  }
  M.screens.session = (root, ctx) => {
    if (ctx.route.sessionId === "new") return pendingSession(root, ctx);
    const { el, button, go, state, route } = ctx,
      t = (s, ...v) =>
        v.reduce(
          (out, value, i) => out.replaceAll(`{${i}}`, String(value)),
          ctx.t?.(s, ...v) ?? s,
        );
    let session = state.sessions.get(route.sessionId),
      group =
        state.groups.get(route.groupKey) ||
        (session && state.groups.get(session.groupKey));
    if (!group) {
      Promise.resolve().then(() => {
        if (!ctx.signal.aborted) go("/host/local", true);
      });
      return {};
    }
    if (!live(session)) {
      const next = group.sessions.find((s) => live(state.sessions.get(s.id)));
      if (!next && route.sessionId === undefined)
        return emptyGroup(root, ctx, group);
      const path = groupTarget(group, ctx, state);
      Promise.resolve().then(() => {
        if (!ctx.signal.aborted) go(path, true);
      });
      return {};
    }

    ctx.rememberSession?.(session, group);
    let selectedId = session.id,
      stateKey = ctx.sessionKey?.(session.id) ?? session.id;
    let viewMode = sessionView(
      state.preferences,
      stateKey,
      Boolean(M.chat?.mount),
    );
    const screen = el("section", undefined, "session screen"),
      header = ctx.header(group.label, "/host/local", () =>
        ctx.backTo("/host/local"),
      ),
      title = header.querySelector("h1"),
      summary = el("small", undefined, "session-summary"),
      liveDot = el("span", undefined, "live-dot"),
      summaryText = el("span", t("Connecting…"));
    summary.append(liveDot, summaryText);
    title.parentElement.append(summary);

    const isConnected = () =>
      state.connection.phase === "ready" &&
      (viewMode === "chat" ||
        (activePane === 1 && splitSession ? secondaryPhase : terminalPhase) ===
          "ready");
    const onSummaryTap = () => {
      if (!isConnected()) {
        if (
          state.connection.phase === "ready" &&
          viewMode !== "chat" &&
          activePane === 1 &&
          splitSession
        ) {
          stopSecondary();
          syncSplit();
        } else ctx.transport?.reconnect?.();
      }
    };
    summary.addEventListener("click", onSummaryTap);
    summary.addEventListener("keydown", (e) => {
      if ((e.key === "Enter" || e.key === " ") && !isConnected()) {
        e.preventDefault();
        onSummaryTap();
      }
    });
    summary.action = onSummaryTap;
    function syncSummary() {
      const activeMessage =
        activePane === 1 && splitSession ? secondaryMessage : terminalMessage;
      const connected = isConnected(),
        chatStatus =
          state.connection.phase === "disconnected" || state.connection.blocked
            ? state.connection.message || "Disconnected"
            : "Connecting…",
        text = connected
          ? ""
          : t(viewMode === "chat" ? chatStatus : activeMessage);
      liveDot.dataset.live = String(connected);
      if (connected) {
        delete summary.dataset.reconnectable;
        summary.removeAttribute?.("role");
        summary.removeAttribute?.("tabindex");
        summary.removeAttribute?.("aria-label");
      } else {
        summary.dataset.reconnectable = "true";
        summary.setAttribute?.("role", "button");
        summary.setAttribute?.("tabindex", "0");
        summary.setAttribute?.("aria-label", `${text} · ${t("Reconnect")}`);
      }
      if (summaryText.textContent !== text) summaryText.textContent = text;
    }
    const modeBtn = button(
      t(viewMode === "chat" ? "Term" : "Chat"),
      () => toggleViewMode(),
      "ghost small mode-toggle",
    );
    header.append(modeBtn);
    const gitBtn = button(
      t("Source Control"),
      () => go(`/git/${activeSession().id}`),
      "icon-button session-git-btn",
      "git",
    );
    header.append(gitBtn);
    const more = button(
      t("Terminal actions"),
      () => actions(activeSession()),
      "icon-button",
      "more",
    );
    more.addEventListener("pointerdown", (e) => e.preventDefault());
    header.append(more);
    screen.append(header);
    const tabs = el("nav", undefined, "session-tabs");
    tabs.setAttribute("aria-label", t("Terminals"));
    const scroll = el("div", undefined, "tab-scroll");
    scroll.setAttribute("role", "tablist");
    scroll.addEventListener("keydown", (e) => {
      const items = [...scroll.children].filter(
        (n) => n.classList?.contains("session-tab") && !n.disabled,
      );
      if (
        !items.length ||
        !["ArrowRight", "ArrowLeft", "Home", "End"].includes(e.key)
      )
        return;
      const cur = Math.max(
          0,
          items.indexOf(globalThis.document?.activeElement),
        ),
        next =
          e.key === "Home"
            ? 0
            : e.key === "End"
              ? items.length - 1
              : (cur + (e.key === "ArrowRight" ? 1 : -1) + items.length) %
                items.length;
      e.preventDefault();
      for (let i = 0; i < items.length; i++)
        items[i].tabIndex = i === next ? 0 : -1;
      items[next].focus();
      revealTabInScroll(scroll, items[next]);
    });
    tabs.append(scroll);
    const tabCountBtn = button("", () => showTabsSheet(), "tab-count-btn"),
      tabCountBox = el("span", "1", "tab-count-box"),
      tabCountAlert = el("span", undefined, "tab-count-alert");
    tabCountAlert.hidden = true;
    tabCountAlert.setAttribute("aria-hidden", "true");
    tabCountBtn.append(tabCountBox, tabCountAlert);
    tabs.append(tabCountBtn);
    let add;
    if (state.snapshot?.capabilities?.session_create) {
      add = button(t("Create Tab"), newSession, "tab-add", "plus");
      tabs.append(add);
    }
    screen.append(tabs);
    // Set once `wide` exists; until then the tab bar stays in the header slot.
    let tabsPlaceable = false;
    const panels = el("div", undefined, "session-panels"),
      primaryPane = el("section", undefined, "terminal-pane primary-pane"),
      chatMount = el("div", undefined, "terminal-mount");
    let mount = el("div", undefined, "terminal-mount");
    chatMount.hidden = true;
    primaryPane.append(mount);
    panels.append(primaryPane);
    screen.append(panels, chatMount);
    root.append(screen);
    let revealTab = true,
      refocus = false,
      titles = (state.titles ||= new Map()),
      handle,
      chatHandle,
      terminalPhase,
      terminalMessage = "Connecting…",
      connectionPhase = state.connection.phase,
      quickHandle,
      retryTimer,
      retryDelay = 1000,
      generation = 0,
      owner = null,
      disposed = false;
    const ignoreDisconnect = (e) => {
      if (
        e &&
        !e.disconnected &&
        e.message !== "Terminal disconnected" &&
        !disposed
      )
        ctx.error(e);
    };
    const tabEntries = new Map(),
      // 다녀온 탭의 터미널을 숨긴 채 붙여 둬 되돌아가면 소켓·attach 없이 바로 보인다.
      parked = new Map(),
      PARK_MAX = 3,
      // 숨긴 탭도 화면 프레임을 계속 받는다. 릴레이 데이터가 새지 않게 오래 안 보면 놓는다.
      PARK_MS = 120000;
    function unpark(id) {
      const entry = parked.get(id);
      if (!entry) return;
      parked.delete(id);
      clearTimeout(entry.parkTimer);
      entry.dead = true;
      entry.handle?.unmount();
      entry.el.remove();
    }
    function park() {
      const entry = owner;
      owner = null;
      if (!entry) return;
      if (entry.phase !== "ready" || !live(state.sessions.get(entry.id))) {
        entry.dead = true;
        entry.handle?.unmount();
        entry.el.remove();
        return;
      }
      entry.handle.setInputActive?.(false);
      Promise.resolve(entry.handle.setVisible?.(false)).catch(ignoreDisconnect);
      entry.el.hidden = true;
      entry.el.remove();
      parked.set(entry.id, entry);
      entry.parkTimer = setTimeout(() => unpark(entry.id), PARK_MS);
      for (const id of parked.keys()) {
        if (parked.size <= PARK_MAX) break;
        unpark(id);
      }
    }
    function syncViewMode() {
      if (disposed) return;
      const inChat = viewMode === "chat" && Boolean(M.chat?.mount);
      handle?.setQuestionActive?.(inChat);
      if (inChat) {
        Promise.resolve(handle?.setVisible?.(false)).catch(ignoreDisconnect);
        mount.hidden = true;
        panels.hidden = true;
        chatMount.hidden = false;
      } else {
        mount.hidden = false;
        panels.hidden = false;
        chatMount.hidden = true;
        Promise.resolve(handle?.setVisible?.(true)).catch(ignoreDisconnect);
      }

      if (!chatHandle && M.chat?.mount)
        chatHandle = M.chat.mount(chatMount, {
          ctx,
          sessionId: session.id,
          agentIcon,
          visible: inChat,
          getQuestion: () => handle?.getQuestion?.(),
          onAnswerQuestion: (token, selected) =>
            handle.replyQuestion(token, selected),
          onSwitchTerm: () => setViewMode("term"),
        });
      chatHandle?.setVisible?.(inChat);
      chatHandle?.setQuestion?.(handle?.getQuestion?.() || null);
      if (inChat) {
        syncSummary();
        chatHandle?.update?.();
        if (M.activeTerminal === handle) M.activeTerminal = null;
      } else {
        if (!handle) attach();
        else if (handle) {
          if (activePane === 0) M.activeTerminal = handle;
          syncSummary();
        }
      }
      placeTabs();
      M.syncBodyFlags?.();
    }
    function setViewMode(next) {
      if (disposed || (next === "chat" && !M.chat?.mount)) return;
      if (next === "chat" && splitSession && activePane === 1) {
        const target = activeSession();
        ctx.savePreferences?.({
          sessionViewModes: {
            ...state.preferences?.sessionViewModes,
            [ctx.sessionKey?.(target.id) ?? target.id]: "chat",
          },
        });
        closeSplit();
        go(
          ctx.groupRoute(state.groups.get(target.groupKey) || group, target.id),
        );
        return;
      }
      if (next === "chat" && splitSession) closeSplit();
      viewMode = next;
      modeBtn.textContent = t(viewMode === "chat" ? "Term" : "Chat");
      modeBtn.setAttribute("aria-label", modeBtn.textContent);
      ctx.savePreferences?.({
        sessionViewModes: {
          ...state.preferences?.sessionViewModes,
          [stateKey]: viewMode,
        },
      });
      syncViewMode();
    }
    function toggleViewMode() {
      setViewMode(viewMode === "chat" ? "term" : "chat");
    }
    function actions(target) {
      target = state.sessions.get(target.id);
      if (!target) return;
      const narrowSearch =
        viewMode === "chat" &&
        typeof chatHandle?.openSearch === "function" &&
        typeof globalThis.matchMedia === "function" &&
        globalThis.matchMedia("(max-width: 430px)")?.matches;
      const entries = [
        ...(target.id === activeSession().id
          ? [
              ...(narrowSearch
                ? [{ label: t("Search messages"), action: () => chatHandle.openSearch() }]
                : []),
              { label: t("Quick actions"), action: quickActions },
              ...(viewMode === "term"
                ? [{ label: t("Select text"), action: screenText }]
                : []),
            ]
          : []),
      ];
      if (state.snapshot?.capabilities?.session_close)
        entries.push({
          label: t("Close terminal"),
          danger: true,
          action: () => confirmCloseSession(target),
        }); // 승인 전 맥락: 스냅샷의 마지막 줄(lines)을 시트 제목 아래에 보여 터미널을 열지 않고도 무엇을 승인하는지 확인한다.
      const context =
        ["Waiting", "Blocked"].includes(target.state) && target.lines?.length
          ? target.lines.join("\n")
          : "";
      ctx.sheet(
        clampHeading(
          cleanTitle(target.title) ||
            titles.get(target.id) ||
            agentName(sessionAgent(target)) ||
            t("Terminal #{0}", target.id),
        ),
        entries,
        [
          target.state && target.state !== "Unknown" ? t(target.state) : "",
          summaryText.textContent,
        ]
          .filter(Boolean)
          .join(" · "),
        context
          ? (body) => {
              const pre = el("pre", context, "sheet-context");
              pre.setAttribute("aria-label", t("Latest terminal output"));
              body.querySelector("h2")?.after(pre);
            }
          : undefined,
      );
    }
    function quickActions() {
      ctx.sheet(
        t("Quick actions"),
        [],
        t(
          "Insert a saved skill, command, or prompt. Press Enter separately to run.",
        ),
        (body, sheetSignal) => {
          const manager = el("div", undefined, "quick-actions-manager");
          body.append(manager);
          quickHandle = commandEditor(
            manager,
            Object.assign(Object.create(ctx), {
              commandSession: activeSession,
              signal: sheetSignal || ctx.signal,
            }),
            (text) => {
              ctx.closeSheet();
              if (viewMode === "chat" && chatHandle?.insertText)
                chatHandle.insertText(text);
              else (M.activeTerminal || handle)?.insertText?.(text);
            },
          );
        },
      );
    }

    function confirmCloseSession(target) {
      const currentActiveId = activeSession().id;
      ctx.sheet(
        t("Close terminal?"),
        [
          {
            label: t("Close terminal"),
            danger: true,
            action: async () => {
              const closingSplit = splitSession?.id === target.id,
                closingPrimaryWithSplit = Boolean(
                  splitSession && target.id === selectedId,
                );
              await ctx.rpc({
                action: "close_terminal",
                session: target.id,
              });
              ctx
                .refresh()
                .then(() => {
                  if (disposed || ctx.signal.aborted) return;
                  if (closingSplit) {
                    if (splitSession?.id === target.id) closeSplit();
                    if (live(state.sessions.get(selectedId))) return;
                  }
                  if (closingPrimaryWithSplit) {
                    const surviving =
                      splitSession && state.sessions.get(splitSession.id);
                    if (live(surviving)) {
                      closePrimary(true);
                      return;
                    }
                  }
                  if (
                    target.id !== currentActiveId &&
                    live(state.sessions.get(currentActiveId))
                  )
                    return;
                  go(groupTarget(state.groups.get(group.key), ctx, state), true);
                })
                .catch(ctx.error);
            },
          },
        ],
        t("Terminal #{0} will be stopped.", target.id),
      );
    }

    function showTabsSheet() {
      const active = activeSession(),
        activeGroup = state.groups.get(active.groupKey) || group,
        all = (activeGroup?.sessions || []).filter(live),
        seen = new Map(),
        labeled = all.map((s) => {
          const agent = sessionAgent(s),
            base =
              cleanTitle(s.title) ||
              titles.get(s.id) ||
              agentName(agent) ||
              t("Shell"),
            n = (seen.get(base) || 0) + 1;
          seen.set(base, n);
          return { s, agent, label: n > 1 ? `${base} ${n}` : base };
        }),
        buckets = [
          [
            "Needs you",
            labeled.filter((x) => ["Waiting", "Blocked"].includes(x.s.state)),
          ],
          ["Working", labeled.filter((x) => x.s.state === "Working")],
          [
            "Everything else",
            labeled.filter(
              (x) => !["Waiting", "Blocked", "Working"].includes(x.s.state),
            ),
          ],
        ].filter(([, items]) => items.length);
      ctx.sheet(t("Tabs"), [], activeGroup?.label, (body) => {
        for (const [heading, items] of buckets) {
          body.append(el("p", t(heading), "eyebrow sheet-section-label"));
          const box = el("div", undefined, "sheet-group tab-sheet-group");
          for (const { s, agent, label } of items) {
            const status = s.exited ? "Exited" : s.state || "Unknown",
              row = el("div", undefined, "tab-sheet-row"),
              main = button(
                "",
                () => {
                  ctx.closeSheet();
                  const latest = state.sessions.get(s.id);
                  if (latest) selectTab(latest);
                },
                "tab-sheet-main",
              ),
              copy = el("span", undefined, "tab-sheet-copy"),
              dot = ctx.dot(status);
            main.setAttribute("aria-label", `${label} · ${t(status)}`);
            main.setAttribute("aria-current", String(s.id === active.id));
            copy.append(
              el("strong", label),
              el("small", t(status), "muted"),
            );
            main.append(dot, agentIcon(agent), copy);
            if (s.id === active.id) {
              const checkWrap = el("span", undefined, "tab-sheet-check");
              checkWrap.append(ctx.icon("check"));
              main.append(checkWrap);
            }
            row.append(main);
            if (state.snapshot?.capabilities?.session_close) {
              row.append(
                button(
                  t("Close terminal"),
                  () => confirmCloseSession(s),
                  "icon-button tab-sheet-close",
                  "close",
                ),
              );
            }
            box.append(row);
          }
          body.append(box);
        }
      });
    }

    function newSession() {
      openNewSessionSheet(ctx, t, create);
    }
    function create(agent) {
      const target = activeSession();
      return ctx.createSession(
        state.groups.get(target.groupKey) || group,
        agent,
        {
          action: "create_terminal",
          cwd_session: target.id,
          ...(agent ? { agent } : {}),
        },
      );
    }
    function agentIcon(agent) {
      return M.agentIcon ? M.agentIcon(agent, ctx) : ctx.icon("terminal");
    }
    function screenText() {
      const text = (M.activeTerminal || handle)?.text?.() || "";
      ctx.sheet(
        t("Terminal text"),
        [],
        t("Touch and hold to select and copy."),
        (body) => {
          const area = el("textarea", undefined, "screen-text");
          area.readOnly = true;
          area.dataset.autofocus = "false";
          area.value = text;
          area.setAttribute("aria-label", t("Terminal text"));
          body.append(area);
          const toBottom = () => {
            area.scrollTop = area.scrollHeight || 0;
          };
          toBottom();
          globalThis.requestAnimationFrame?.(toBottom);
        },
      );
    }
    function clearTabs() {
      for (const e of tabEntries.values()) {
        e.abort.abort();
        e.stop?.();
      }
      tabEntries.clear();
    }
    function ended(id) {
      Promise.resolve()
        .then(() => {
          if (disposed || ctx.signal.aborted) return;
          const target = state.sessions.get(id);
          if (target) target.exited = true;
          draw();
          if (!disposed && !ctx.signal.aborted) return ctx.refresh();
        })
        .catch(ctx.error);
    }
    function cancelRetry() {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
    function retry() {
      if (disposed || retryTimer || state.connection.phase !== "ready") return;
      const current = generation;
      retryTimer = setTimeout(() => {
        retryTimer = null;
        if (
          !disposed &&
          current === generation &&
          state.connection.phase === "ready"
        )
          attach();
      }, retryDelay);
      retryDelay = Math.min(retryDelay * 2, 15000);
    }
    // Rex-style phones (<600px): the tab pill sits in the terminal dock, right above the key bar.
    // Tablet widths (>=600px) keep the top tab strip consistently across portrait and landscape.
    function placeTabs() {
      if (disposed || !tabsPlaceable) return;
      const prevDock = tabs.dataset.dock || "";
      const slot =
        viewMode === "term" &&
        !splitSession &&
        !tablet.matches &&
        !wide.matches
          ? handle?.dockSlot
          : null;
      if (slot) {
        if (tabs.parentElement !== slot) slot.append(tabs);
        tabs.dataset.dock = "true";
      } else {
        if (tabs.parentElement !== screen) screen.insertBefore(tabs, panels);
        delete tabs.dataset.dock;
      }
      if ((tabs.dataset.dock || "") !== prevDock) {
        lastTabSig = "";
        M.syncBodyFlags?.();
      }
    }
    function attach() {
      if (disposed) return;
      cancelRetry();
      ++generation;
      const target = session,
        key = stateKey;
      if (
        owner?.id === target.id &&
        !owner.dead &&
        !parked.has(target.id) &&
        typeof owner.handle?.reconnect === "function"
      ) {
        owner.phase = "connecting";
        owner.message = "Reconnecting…";
        terminalPhase = "connecting";
        terminalMessage = "Reconnecting…";
        owner.handle.reconnect();
        syncSummary();
        placeTabs();
        return;
      }
      if (owner?.id === target.id && !parked.has(target.id)) {
        owner.dead = true;
        owner.handle?.unmount();
        owner.el.remove();
        owner = null;
      }
      park();
      handle = null;
      const saved = parked.get(target.id);
      if (saved) {
        parked.delete(target.id);
        clearTimeout(saved.parkTimer);
        if (![...parked.values()].some((e) => e.el === mount)) mount.remove();
        owner = saved;
        mount = saved.el;
        handle = saved.handle;
        terminalPhase = saved.phase;
        terminalMessage = saved.message;
        mount.hidden = viewMode === "chat";
        primaryPane.append(mount);
        handle.setInputActive?.(activePane === 0);
        handle.setQuestionActive?.(viewMode === "chat");
        Promise.resolve(handle.setVisible?.(viewMode !== "chat")).catch(
          ignoreDisconnect,
        );
        if (viewMode !== "chat" && activePane === 0) M.activeTerminal = handle;
        syncSummary();
        placeTabs();
        return;
      }
      const self = (owner = {
        id: target.id,
        el: el("div", undefined, "terminal-mount"),
        handle: null,
        phase: undefined,
        message: "Connecting…",
        dead: false,
      });
      const mine = () => !disposed && !self.dead && owner === self;
      if (![...parked.values()].some((e) => e.el === mount)) mount.remove();
      mount = self.el;
      mount.hidden = viewMode === "chat";
      primaryPane.append(mount);
      handle = self.handle = M.terminal.mount(mount, {
        sessionId: target.id,
        stateKey: key,
        connect: () => ctx.transport.terminalConnect(),
        onRouteChange: (fn) => ctx.transport.onRouteChange?.(fn),
        visible: viewMode !== "chat",
        questionActive: viewMode === "chat",
        onQuestion: (question, status) => {
          if (mine()) chatHandle?.setQuestion?.(question, status);
        },
        onQuestionOpen: M.chat?.mount
          ? () => chatHandle?.openQuestion?.()
          : undefined,
        preferences: {
          ...state.preferences,
          ...(splitSession
            ? { fitToPhone: state.preferences.fitToPhone ?? true }
            : {}),
          inputMode:
            state.preferences.terminalInputModes?.[key] ||
            state.preferences.inputMode,
        },
        onPreferenceChange: (patch) => {
          if (patch.inputMode)
            ctx.savePreferences({
              terminalInputModes: {
                ...state.preferences.terminalInputModes,
                [key]: patch.inputMode,
              },
            });
          else ctx.savePreferences(patch);
        },
        onStatus: (status) => {
          if (disposed || self.dead) return;
          self.phase = status.phase;
          self.message = status.message || "Connecting…";
          if (owner !== self) {
            if (status.phase !== "ready") unpark(self.id);
            return;
          }
          terminalPhase = status.phase;
          terminalMessage = status.message || "Connecting…";
          if (status.typing && status.phase !== "ready") refocus = true;
          if (status.phase === "ready") {
            retryDelay = 1000;
            cancelRetry();
            if (refocus) {
              refocus = false;
              if (viewMode !== "chat") handle?.focus();
            }
          } else if (status.phase === "disconnected") retry();
          else if (status.phase === "ended") ended(target.id);
          syncSummary();
          if (status.error) ctx.error(status.error);
        },
        onPhoto: (file) => ctx.photo(target.id, file),
        onFile:
          state.snapshot?.capabilities?.file_attachments && ctx.attachFile
            ? (file) => ctx.attachFile(target.id, file, { insert: true })
            : undefined,
        onEditKeys: () => go("/settings/terminal"),
        onTitle: (title) => {
          if (disposed || self.dead) return;
          const clean = cleanTitle(title);
          if (clean === (titles.get(target.id) || "")) return;
          if (clean) titles.set(target.id, clean);
          else titles.delete(target.id);
          draw();
        },
      });
      handle.setInputActive?.(activePane === 0);
      if (viewMode !== "chat" && activePane === 0) M.activeTerminal = handle;
      placeTabs();
      M.syncBodyFlags?.();
    }

    const tablet = globalThis.matchMedia?.("(min-width:600px)") || {
        matches: false,
      },
      wide = globalThis.matchMedia?.("(min-width:1000px)") || {
        matches: false,
      },
      splitKey = ctx.sessionKey?.("tabletSplit") ?? "tabletSplit",
      savedSplit = state.preferences?.tabletSplits?.[splitKey];
    let direction = ["auto", "columns", "rows"].includes(savedSplit?.direction)
        ? savedSplit.direction
        : "auto",
      panelWidth =
        panels.clientWidth ||
        root.clientWidth ||
        (typeof window !== "undefined" && window.innerWidth) ||
        0;
    let splitSession = state.sessions.get(savedSplit?.session),
      activePane = savedSplit?.active === 1 ? 1 : 0,
      secondary,
      secondaryHandle,
      secondaryMount,
      secondaryTitle,
      secondaryRetry,
      secondaryPhase,
      secondaryMessage = "Connecting…",
      secondaryGeneration = 0;
    const splitAbort = new AbortController();
    if (
      viewMode === "chat" ||
      !live(splitSession) ||
      splitSession.id === selectedId
    ) {
      splitSession = null;
      activePane = 0;
    }
    tabsPlaceable = true;
    const splitButton = button(
      t("Split terminal"),
      chooseSplit,
      "ghost small split-toggle",
    );
    header.insertBefore(splitButton, more);

    const directionNames = {
        auto: "Automatic",
        columns: "Side by side",
        rows: "Stacked",
      },
      splitControls = el("div", undefined, "split-controls"),
      directionButton = button("", chooseDirection, "ghost split-direction");
    splitControls.hidden = true;
    splitControls.append(directionButton);
    screen.insertBefore(splitControls, panels);
    function syncDirection() {
      const winW = Number(globalThis.innerWidth) || 0,
        winH = Number(globalThis.innerHeight) || 0,
        landscapeWide = winW >= 900 && winH > 0 && winW > winH,
        minAuto = landscapeWide ? 640 : 800,
        minCols = landscapeWide ? 600 : 721,
        columns =
          direction === "columns"
            ? panelWidth >= minCols
            : direction === "auto" && panelWidth >= minAuto,
        layout = columns ? "columns" : "rows",
        fallback = direction === "columns" && !columns;
      panels.dataset.layout = layout;
      directionButton.dataset.direction = direction;
      directionButton.dataset.fallback = String(fallback);
      const effective = t(
          fallback
            ? "Stacked: panes would be too narrow"
            : directionNames[layout],
        ),
        label =
          direction === "auto"
            ? `${t(directionNames.auto)} · ${effective}`
            : effective;
      if (directionButton.title !== label)
        directionButton.replaceChildren(ctx.icon(layout), el("span", label));
      directionButton.setAttribute(
        "aria-label",
        t("Split direction") + ": " + label,
      );
      directionButton.title = label;
    }
    function chooseDirection() {
      ctx.sheet(t("Split direction"), [], undefined, (body) => {
        const choices = el("div", undefined, "split-direction-choices");
        for (const value of ["auto", "columns", "rows"]) {
          const b = button(
            t(directionNames[value]),
            () => {
              direction = value;
              ctx.closeSheet();
              syncDirection();
              persistSplit();
            },
            "ghost split-direction-choice",
          );
          b.dataset.direction = value;
          b.setAttribute("aria-pressed", String(direction === value));
          b.prepend(ctx.icon(value === "rows" ? "rows" : "columns"));
          choices.append(b);
        }
        body.append(choices);
      });
    }
    const primaryHeader = el("header", undefined, "pane-header"),
      primaryTitle = button("", () => activate(0, true), "ghost pane-title");
    primaryHeader.hidden = true;
    primaryHeader.append(
      primaryTitle,
      button(t("Close pane"), () => closePrimary(), "icon-button pane-close", "close"),
    );
    primaryPane.insertBefore(primaryHeader, mount);
    primaryPane.dataset.session = selectedId;
    // The daemon reports a launch whose login shell is stuck before the agent started.
    const startupStall = el("div", undefined, "connection-banner startup-stall");
    startupStall.hidden = true;
    startupStall.setAttribute("role", "status");
    screen.insertBefore(startupStall, panels);
    function drawStartupStall() {
      const command = session?.startup_stall;
      startupStall.hidden = !command;
      const text = command
        ? t("The agent has not started. A shell startup file is stuck at {0}.", command)
        : "";
      if (startupStall.textContent !== text) startupStall.textContent = text;
    }
    function activeSession() {
      return activePane === 1 && splitSession
        ? state.sessions.get(splitSession.id) || session
        : session;
    }
    function paneLabel(target) {
      return `${state.groups.get(target.groupKey)?.label || group.label} · ${cleanTitle(target.title) || titles.get(target.id) || agentName(sessionAgent(target)) || t("Terminal")} #${target.id}`;
    }
    function drawPaneTitle(button, target, index) {
      if (!button || !target) return;
      const label = paneLabel(target),
        status = target.exited ? "Exited" : target.state || "Unknown";
      const signature = label + "\n" + status;
      if (button.dataset.signature !== signature) {
        button.dataset.signature = signature;
        button.replaceChildren(
          ctx.dot(status),
          el("span", label, "pane-label"),
          el("span", t("Active"), "pane-active"),
        );
      }
      button.setAttribute(
        "aria-label",
        label + " · " + t(activePane === index ? "Active" : "Activate pane"),
      );
      button.title = label;
      button.setAttribute("aria-pressed", String(activePane === index));
    }
    function selectTab(target) {
      if (disposed || target.id === activeSession().id) return;
      const route = ctx.groupRoute(
        state.groups.get(target.groupKey) || group,
        target.id,
      );
      const targetKey = ctx.sessionKey?.(target.id) ?? target.id;
      const targetMode = sessionView(
        state.preferences,
        targetKey,
        Boolean(M.chat?.mount),
      );
      // 같은 화면에서 터미널만 바꿔 붙인다. 경로 이동은 헤더·탭·도크까지 다시 만들어 전환이 느려진다.
      const inPlace =
        !splitSession &&
        viewMode !== "chat" &&
        targetMode !== "chat" &&
        ctx.setRoute;
      if (!splitSession && !inPlace) {
        go(route);
        return;
      }
      if (
        splitSession &&
        target.id === (activePane === 1 ? selectedId : splitSession.id)
      )
        return;

      if (inPlace) ctx.setRoute(route);
      if (splitSession && activePane === 1) {
        if (viewMode === "chat") {
          closeSplit();
          go(route);
          return;
        }
        stopSecondary();
        splitSession = target;
      } else {
        chatHandle?.unmount();
        chatHandle = null;
        chatMount.replaceChildren?.();
        session = target;
        selectedId = target.id;
        stateKey = targetKey;
        group = state.groups.get(target.groupKey) || group;
        primaryPane.dataset.session = selectedId;
        refocus = false;
        retryDelay = 1000;
        if (viewMode === "chat") closeSplit();
        else attach();
        syncViewMode();
      }
      syncSplit();
      persistSplit();
      revealTab = true;
      draw();
      syncSummary();
    }
    function closePrimary(replace = false) {
      if (!splitSession) return;
      const target = splitSession,
        targetGroup = state.groups.get(target.groupKey) || group;
      closeSplit(false);
      teardown();
      go(ctx.groupRoute(targetGroup, target.id), replace === true);
    }
    function persistSplit() {
      const value = splitSession
        ? { session: splitSession.id, active: activePane, direction }
        : null;
      if (
        JSON.stringify(state.preferences?.tabletSplits?.[splitKey] ?? null) !==
        JSON.stringify(value)
      )
        ctx.savePreferences?.({
          tabletSplits: {
            ...state.preferences?.tabletSplits,
            [splitKey]: value,
          },
        });
    }
    function activate(index, focus = false) {
      const next = splitSession ? index : 0,
        changed = next !== activePane,
        typing =
          next !== activePane &&
          [primaryPane, secondary].some(
            (p) =>
              p?.contains?.(globalThis.document?.activeElement) &&
              /^(TEXTAREA|INPUT)$/.test(
                globalThis.document.activeElement?.tagName,
              ),
          );
      activePane = next;
      handle?.setInputActive?.(activePane === 0);
      secondaryHandle?.setInputActive?.(activePane === 1);
      primaryPane.dataset.active = String(activePane === 0);
      if (secondary) secondary.dataset.active = String(activePane === 1);
      M.activeTerminal =
        viewMode === "chat"
          ? null
          : activePane === 1
            ? secondaryHandle
            : handle;
      persistSplit();
      const activeId = activeSession()?.id;
      if (activeId !== undefined && (state.ui ||= {}).activeSessionId !== activeId) {
        state.ui.activeSessionId = activeId;
        ctx.syncSidebar?.();
      }
      drawPaneTitle(primaryTitle, session, 0);
      drawPaneTitle(secondaryTitle, splitSession, 1);
      if (changed) draw();
      syncSummary();
      if (focus || typing) M.activeTerminal?.focus();
    }
    function stopSecondary() {
      clearTimeout(secondaryRetry);
      secondaryRetry = null;
      secondaryGeneration++;
      secondaryPhase = null;
      secondaryMessage = "Connecting…";
      const old = secondaryHandle;
      secondaryHandle = null;
      old?.unmount();
      if (M.activeTerminal === old) M.activeTerminal = null;
    }
    function attachSecondary() {
      if (disposed || secondaryHandle || !splitSession) return;
      const target = state.sessions.get(splitSession.id);
      if (!target) return;
      unpark(target.id);
      const generation = ++secondaryGeneration,
        key = ctx.sessionKey?.(target.id) ?? target.id;
      secondaryMount.replaceChildren();
      secondaryHandle = M.terminal.mount(secondaryMount, {
        sessionId: target.id,
        stateKey: key,
        connect: () => ctx.transport.terminalConnect(),
        onRouteChange: (fn) => ctx.transport.onRouteChange?.(fn),
        preferences: {
          ...state.preferences,
          fitToPhone: state.preferences.fitToPhone ?? true,
          inputMode:
            state.preferences.terminalInputModes?.[key] ||
            state.preferences.inputMode,
        },
        onPreferenceChange: (patch) => {
          if (patch.inputMode)
            ctx.savePreferences({
              terminalInputModes: {
                ...state.preferences.terminalInputModes,
                [key]: patch.inputMode,
              },
            });
          else ctx.savePreferences(patch);
        },
        onPhoto: (file) => ctx.photo(target.id, file),
        onFile:
          state.snapshot?.capabilities?.file_attachments && ctx.attachFile
            ? (file) => ctx.attachFile(target.id, file, { insert: true })
            : undefined,
        onEditKeys: () => go("/settings/terminal"),
        onStatus: (status) => {
          if (disposed || generation !== secondaryGeneration) return;
          secondaryPhase = status.phase;
          secondaryMessage = status.message || "Connecting…";
          syncSummary();
          if (status.error) ctx.error(status.error);
          if (status.phase === "ended") ended(target.id);
          if (
            status.phase === "disconnected" &&
            state.connection.phase === "ready" &&
            !secondaryRetry
          )
            secondaryRetry = setTimeout(() => {
              secondaryRetry = null;
              if (
                !disposed &&
                generation === secondaryGeneration &&
                state.connection.phase === "ready" &&
                typeof secondaryHandle?.reconnect === "function"
              ) {
                secondaryPhase = "connecting";
                secondaryMessage = "Reconnecting…";
                secondaryHandle.reconnect();
                syncSummary();
                return;
              }
              stopSecondary();
              if (state.connection.phase === "ready") syncSplit();
            }, 1000);
        },
        onTitle: (label) => {
          if (disposed || generation !== secondaryGeneration) return;
          const clean = cleanTitle(label);
          if (clean) titles.set(target.id, clean);
          else titles.delete(target.id);
          drawPaneTitle(secondaryTitle, target, 1);
          draw();
        },
      });
      if (activePane === 1) M.activeTerminal = secondaryHandle;
    }
    let splitCreating = false;
    function sessionGroupOf(s) {
      if (!s) return null;
      if (s.groupKey && state.groups.has(s.groupKey))
        return state.groups.get(s.groupKey);
      if (s.worktree_key && state.groups.has(s.worktree_key))
        return state.groups.get(s.worktree_key);
      for (const g of state.groups.values()) {
        if (g.sessions?.some((x) => x.id === s.id)) return g;
      }
      return null;
    }
    function sessionRepoKeyOf(s, g = sessionGroupOf(s)) {
      return g?.repoKey || g?.repo_key || s?.repo_key || "";
    }
    function openInSplit(target) {
      if (disposed || !target || !live(target) || target.id === selectedId)
        return;
      stopSecondary();
      splitSession = target;
      activePane = 1;
      if (viewMode === "chat") setViewMode("term");
      syncSplit();
      persistSplit();
      draw();
    }
    async function createSplitSession(agent = "") {
      if (disposed || splitCreating) return;
      const primary = state.sessions.get(selectedId) || session;
      if (!primary || !live(primary)) return;
      if (state.connection.phase !== "ready" || state.cached) {
        ctx.error?.(Error("Reconnect to desktop first"));
        return;
      }
      const targetGroup = sessionGroupOf(primary) || group,
        createGen = generation;
      splitCreating = true;
      splitButton.disabled = true;
      ctx.transport?.prewarmTerminal?.();
      try {
        const result = await ctx.rpc({
          action: "create_terminal",
          cwd_session: primary.id,
          ...(agent ? { agent } : {}),
        });
        if (disposed || ctx.signal?.aborted || createGen !== generation) return;
        const id = Number(result?.session);
        if (!Number.isSafeInteger(id) || id <= 0)
          throw Error("Unexpected daemon response");
        let target = state.sessions.get(id);
        if (!target) {
          const gKey = targetGroup?.key || primary.groupKey || group.key;
          target = {
            id,
            agent: agent || "",
            title: "",
            state: "Unknown",
            exited: false,
            lines: [],
            cwd: primary.cwd || targetGroup?.path || "",
            worktree_key: gKey,
            repo_key: targetGroup?.repoKey || primary.repo_key,
            group_label: targetGroup?.label || primary.group_label,
            group_path: targetGroup?.path || primary.group_path,
            branch: primary.branch ?? targetGroup?.branch ?? null,
            state_since_unix_ns: `${Date.now()}000000`,
            groupKey: gKey,
          };
          (state.expected ||= new Map()).set(id, {
            session: target,
            at: Date.now(),
          });
          state.sessions.set(id, target);
          if (targetGroup && !targetGroup.sessions.some((x) => x.id === id)) {
            targetGroup.sessions.push(target);
          }
        }
        openInSplit(target);
        ctx.refresh?.().catch(() => {});
      } catch (e) {
        if (!disposed && !ctx.signal?.aborted) ctx.error?.(e);
      } finally {
        splitCreating = false;
        if (!disposed) splitButton.disabled = false;
      }
    }
    function chooseSplit() {
      const primary = state.sessions.get(selectedId) || session,
        primaryGroup = sessionGroupOf(primary) || group,
        primaryRepoKey = sessionRepoKeyOf(primary, primaryGroup),
        primaryGroupKey = primaryGroup?.key || primary?.groupKey || "",
        projectLabel =
          (primaryRepoKey &&
            state.snapshot?.repositories?.find((r) => r.key === primaryRepoKey)
              ?.label) ||
          primaryGroup?.label ||
          group?.label ||
          "",
        canCreate = !!state.snapshot?.capabilities?.session_create;
      if (canCreate) ctx.transport?.prewarmTerminal?.();
      const candidates = [...state.sessions.values()]
        .filter((s) => {
          if (s.id === selectedId || !live(s)) return false;
          const sg = sessionGroupOf(s);
          if (primaryRepoKey)
            return sessionRepoKeyOf(s, sg) === primaryRepoKey;
          return (sg?.key || s.groupKey || "") === primaryGroupKey;
        })
        .sort((a, b) => {
          const aSame =
              (sessionGroupOf(a)?.key || a.groupKey || "") === primaryGroupKey
                ? 0
                : 1,
            bSame =
              (sessionGroupOf(b)?.key || b.groupKey || "") === primaryGroupKey
                ? 0
                : 1;
          return aSame - bSame;
        });
      const dotClass = (s) =>
        s.state === "Waiting"
          ? "waiting"
          : s.state === "Blocked"
            ? "blocked"
            : s.state === "Working"
              ? "working"
              : s.state === "Done"
                ? "done"
                : "unknown";
      const items = candidates.map((s) => {
        const sg = sessionGroupOf(s),
          wsLabel = sg?.label || "",
          agent = sessionAgent(s),
          provider = agent ? agentName(agent) || agent : t("Terminal"),
          itemTitle = cleanTitle(s.title) || titles.get(s.id) || provider,
          meta = [wsLabel, provider, `#${s.id}`].filter(Boolean).join(" · ");
        return {
          label: [wsLabel, `${itemTitle} #${s.id}`].filter(Boolean).join(" · "),
          title: itemTitle,
          meta,
          agent,
          status: dotClass(s),
          current: splitSession?.id === s.id,
          action: () => openInSplit(s),
        };
      });
      const description =
        canCreate || candidates.length
          ? projectLabel || undefined
          : t("No other sessions in this project.");
      ctx.sheet(
        t("Open beside this terminal"),
        items,
        description,
        (body) => {
          const existingGroup = Array.from(body.children || []).find((n) =>
            String(n.className || "")
              .split(/\s+/)
              .includes("sheet-group"),
          );
          let sectionHeading = null;
          if (existingGroup && canCreate) {
            sectionHeading = el(
              "p",
              t("Sessions in this project"),
              "eyebrow sheet-section-label",
            );
            body.insertBefore(sectionHeading, existingGroup);
          }
          if (canCreate) {
            const newGroup = el("div", undefined, "sheet-group split-new-group"),
              newBtn = button(
                "",
                async () => {
                  ctx.closeSheet();
                  await createSplitSession("");
                },
                "sheet-action split-session-row split-new-terminal",
              ),
              badge = el("span", undefined, "agent-row-badge split-new-badge"),
              copy = el("span", undefined, "split-session-copy"),
              plus = el("span", undefined, "split-new-plus");
            newBtn.disabled =
              state.connection.phase !== "ready" ||
              !!state.cached ||
              splitCreating;
            newBtn.setAttribute("aria-label", t("New terminal"));
            badge.append(agentIcon(""));
            copy.append(
              el("strong", t("New terminal"), "split-session-title"),
              el(
                "small",
                primaryGroup?.label || group.label,
                "split-session-meta muted",
              ),
            );
            plus.append(ctx.icon("plus"));
            newBtn.append(badge, copy, plus);
            newGroup.append(newBtn);
            const anchor = sectionHeading || existingGroup;
            if (anchor) body.insertBefore(newGroup, anchor);
            else body.append(newGroup);
          }
          if (!candidates.length && canCreate) {
            body.append(
              el(
                "p",
                t("No other sessions in this project."),
                "muted split-empty-note",
              ),
            );
          }
        },
      );
    }
    function closeSplit(redraw = true) {
      stopSecondary();
      splitSession = null;
      secondary?.remove();
      secondary = null;
      activePane = 0;
      primaryPane.hidden = false;
      panels.classList.remove("is-split");
      splitControls.hidden = true;
      primaryHeader.hidden = true;
      if (redraw) {
        if (!handle && viewMode === "term") attach();
        activate(0);
        placeTabs();
        draw();
      } else persistSplit();
    }
    function syncSplit() {
      if (disposed) return;
      splitButton.hidden = !wide.matches && !splitSession;
      splitControls.hidden = !splitSession;
      primaryHeader.hidden = !splitSession;
      syncDirection();
      const enteringSplit = !!splitSession && !secondary;
      const target = splitSession && state.sessions.get(splitSession.id);
      if (splitSession && !live(target)) {
        closeSplit();
        return;
      }
      panels.classList.toggle("is-split", !!splitSession);
      placeTabs();
      if (!splitSession) {
        primaryPane.hidden = false;
        return;
      }
      splitSession = target;
      if (!secondary) {
        secondary = el("section", undefined, "terminal-pane secondary-pane");
        const bar = el("header", undefined, "pane-header");
        secondaryTitle = button(
          "",
          () => activate(1, true),
          "ghost pane-title",
        );
        bar.append(
          secondaryTitle,
          button(
            t("Close pane"),
            closeSplit,
            "icon-button pane-close",
            "close",
          ),
        );
        secondaryMount = el("div", undefined, "terminal-mount");
        secondary.dataset.session = splitSession.id;
        secondary.append(bar, secondaryMount);
        panels.append(secondary);
        secondary.addEventListener("pointerdown", () => activate(1), {
          signal: splitAbort.signal,
        });
        secondary.addEventListener("focusin", () => activate(1), {
          signal: splitAbort.signal,
        });
      }
      secondary.dataset.session = splitSession.id;
      drawPaneTitle(primaryTitle, session, 0);
      drawPaneTitle(secondaryTitle, target, 1);

      primaryPane.hidden = false;
      secondary.hidden = false;
      if (!handle && viewMode === "term") attach();
      attachSecondary();
      if (
        enteringSplit &&
        state.preferences.fitToPhone !== false &&
        handle &&
        terminalPhase === "ready"
      )
        Promise.resolve(handle.fitToPhone(true, false)).catch(ignoreDisconnect);
      activate(activePane);
    }
    primaryPane.addEventListener("pointerdown", () => activate(0), {
      signal: splitAbort.signal,
    });
    primaryPane.addEventListener("focusin", () => activate(0), {
      signal: splitAbort.signal,
    });
    function resumeTerminal() {
      if (
        disposed ||
        globalThis.document?.hidden ||
        state.connection.phase !== "ready"
      )
        return;
      if (terminalPhase === "disconnected") {
        cancelRetry();
        retryDelay = 1000;
        attach();
      }
      if (
        splitSession &&
        secondaryPhase === "disconnected" &&
        typeof secondaryHandle?.reconnect === "function"
      ) {
        clearTimeout(secondaryRetry);
        secondaryRetry = null;
        secondaryPhase = "connecting";
        secondaryMessage = "Reconnecting…";
        secondaryHandle.reconnect();
        syncSummary();
      }
    }
    globalThis.document?.addEventListener?.("visibilitychange", resumeTerminal, {
      signal: splitAbort.signal,
    });
    globalThis.addEventListener?.("online", resumeTerminal, {
      signal: splitAbort.signal,
    });
    tablet.addEventListener?.("change", placeTabs);
    wide.addEventListener?.("change", syncSplit);
    const panelObserver = globalThis.ResizeObserver
      ? new ResizeObserver((entries) => {
          panelWidth = entries[0].contentRect.width;
          syncDirection();
        })
      : null;
    panelObserver?.observe(panels);
    function teardown() {
      if (disposed) return;
      disposed = true;
      generation++;
      splitAbort.abort();
      tablet.removeEventListener?.("change", placeTabs);
      wide.removeEventListener?.("change", syncSplit);
      panelObserver?.disconnect();
      stopSecondary();
      clearTabs();
      cancelRetry();
      handle?.unmount();
      for (const id of [...parked.keys()]) unpark(id);
      chatHandle?.unmount();
      if (
        state.ui?.activeSessionId === selectedId ||
        state.ui?.activeSessionId === splitSession?.id
      ) {
        delete state.ui.activeSessionId;
        ctx.syncSidebar?.();
      }
      if (M.activeTerminal === handle) M.activeTerminal = null;
      M.syncBodyFlags?.();
    }
    let lastTabSig = "";
    function draw() {
      if (disposed) return;
      quickHandle?.update?.();
      session = state.sessions.get(selectedId);
      drawStartupStall();
      group =
        state.groups.get(group.key) ||
        (session && state.groups.get(session.groupKey));
      if (!group || !live(session)) {
        const survivingSplit =
          splitSession && state.sessions.get(splitSession.id);
        if (live(survivingSplit)) {
          closePrimary(true);
          return;
        }
        teardown();
        go(groupTarget(group, ctx, state), true);
        return;
      }
      const active = activeSession(),
        activeGroup = state.groups.get(active.groupKey) || group;
      if ((state.ui ||= {}).activeSessionId !== active.id) {
        state.ui.activeSessionId = active.id;
        ctx.syncSidebar?.();
      }
      ctx.rememberSession?.(active, activeGroup);
      title.textContent = activeGroup.label;
      gitBtn.hidden = active.branch === null || active.branch === undefined;
      gitBtn.disabled = state.connection.phase !== "ready";
      tabs.setAttribute(
        "aria-label",
        t(splitSession ? "Terminals in active pane" : "Terminals"),
      );
      if (splitSession) tabs.dataset.activePane = String(activePane);
      else delete tabs.dataset.activePane;
      const liveSessions = activeGroup.sessions.filter(live),
        canCreate = Boolean(state.snapshot?.capabilities?.session_create),
        tabSig = JSON.stringify([
          active.id,
          splitSession?.id ?? null,
          activePane,
          tabs.dataset.dock || "",
          canCreate,
          liveSessions.map((s) => [
            s.id,
            s.exited,
            s.state || "Unknown",
            cleanTitle(s.title) || titles.get(s.id) || "",
            sessionAgent(s),
          ]),
        ]);
      if (revealTab || tabSig !== lastTabSig) {
        lastTabSig = tabSig;
        const left = scroll.scrollLeft,
          bounds =
            scroll.clientWidth > 0 && scroll.getBoundingClientRect
              ? scroll.getBoundingClientRect()
              : null,
          visibleTabs = bounds
            ? Array.from(scroll.children).filter((tab) => {
                const r = tab.getBoundingClientRect();
                return r.right > bounds.left && r.left < bounds.right;
              })
            : [],
          anchor =
            visibleTabs.find(
              (tab) => tab.getAttribute?.("aria-selected") === "true",
            ) || visibleTabs[0],
          anchorLeft = anchor?.getBoundingClientRect().left,
          seen = new Map(),
          wanted = new Set(),
          tabNodes = [];
        for (const s of liveSessions) {
          const status = s.exited ? "Exited" : s.state || "Unknown",
            agent = sessionAgent(s),
            base =
              cleanTitle(s.title) ||
              titles.get(s.id) ||
              agentName(agent) ||
              t("Shell"),
            n = (seen.get(base) || 0) + 1;
          seen.set(base, n);
          const label = n > 1 ? `${base} ${n}` : base;
          wanted.add(s.id);
          let e = tabEntries.get(s.id);
          if (!e) {
            const abort = new AbortController(),
              tab = button(
                "",
                () => {
                  const latest = state.sessions.get(s.id);
                  if (latest) selectTab(latest);
                },
                "session-tab",
              ),
              dot = ctx.dot(status),
              labelNode = el("span", undefined, "tab-label");
            tab.append(dot, labelNode);
            e = { tab, dot, label: labelNode, abort, agent: null, mark: null };
            e.stop = ctx.longPress(
              tab,
              () => {
                const latest = state.sessions.get(s.id);
                if (latest) actions(latest);
              },
              abort.signal,
            );
            tab.addEventListener(
              "contextmenu",
              (event) => {
                event.preventDefault();
                const latest = state.sessions.get(s.id);
                if (latest) actions(latest);
              },
              { signal: abort.signal },
            );
            tabEntries.set(s.id, e);
          }
          const { tab } = e;
          tab.dataset.session = s.id;
          tab.disabled =
            !!splitSession &&
            s.id === (activePane === 1 ? selectedId : splitSession.id);
          tab.tabIndex = s.id === active.id ? 0 : -1;
          tab.setAttribute("role", "tab");
          tab.setAttribute("aria-selected", String(s.id === active.id));
          tab.setAttribute(
            "aria-label",
            `${label} · ${t(status)} · ${t("Terminal #{0}", s.id)}`,
          );
          tab.title = `${label} · ${t(status)}`;
          e.dot.className = `status-dot ${status.toLowerCase()}`;
          e.dot.setAttribute("aria-label", t(status));
          if (e.agent !== agent) {
            e.mark?.remove();
            e.mark = agentIcon(agent);
            e.agent = agent;
            tab.insertBefore(e.mark, e.label);
          }
          if (e.label.textContent !== label) e.label.textContent = label;
          tabNodes.push(tab);
        }
        for (const [id, e] of tabEntries)
          if (!wanted.has(id)) {
            e.abort.abort();
            e.stop?.();
            e.tab.remove();
            tabEntries.delete(id);
          }
        const focused = globalThis.document?.activeElement;
        let before = null;
        for (const tab of tabNodes.reverse()) {
          if (
            tab.parentElement !== scroll ||
            (tab.nextSibling !== before &&
              tab !== focused &&
              !tab.contains?.(focused))
          )
            scroll.insertBefore(tab, before);
          before = tab;
        }
        if (revealTab) {
          revealTab = false;
          revealTabInScroll(scroll, scroll.querySelector("[aria-selected=true]"));
        } else {
          scroll.scrollLeft = left;
          if (anchor?.parentElement === scroll)
            scroll.scrollLeft += anchor.getBoundingClientRect().left - anchorLeft;
        }
        const bgNeedsYou = liveSessions.some(
          (s) => s.id !== active.id && ["Waiting", "Blocked"].includes(s.state),
        );
        tabCountBox.textContent =
          liveSessions.length > 99 ? "99+" : String(liveSessions.length);
        tabCountAlert.hidden = !bgNeedsYou;
        tabCountBtn.setAttribute(
          "aria-label",
          t("Tabs ({0})", liveSessions.length),
        );
        tabCountBtn.title = t("Tabs ({0})", liveSessions.length);
      }
      if (canCreate) {
        if (!add) {
          add = button(t("Create Tab"), newSession, "tab-add", "plus");
          tabs.append(add);
        }
        add.hidden = false;
        add.disabled = state.connection.phase !== "ready";
      } else if (add) add.hidden = true;
      chatHandle?.update?.();
      if (
        state.connection.phase === "ready" &&
        ["disconnected", "error"].includes(terminalPhase) &&
        (connectionPhase !== "ready" || !document.hidden)
      ) {
        if (connectionPhase !== "ready") attach();
      }
      if (state.connection.phase !== "ready") cancelRetry();
      else if (terminalPhase === "disconnected") retry();
      if (
        connectionPhase !== "ready" &&
        state.connection.phase === "ready" &&
        ["disconnected", "error"].includes(secondaryPhase)
      ) {
        if (typeof secondaryHandle?.reconnect === "function") {
          clearTimeout(secondaryRetry);
          secondaryRetry = null;
          secondaryPhase = "connecting";
          secondaryMessage = "Reconnecting…";
          secondaryHandle.reconnect();
          syncSummary();
        } else stopSecondary();
      }
      connectionPhase = state.connection.phase;
      if (splitSession) syncSplit();
    }
    draw();
    if (!disposed) {
      if (!handle && (!splitSession || wide.matches || activePane === 0))
        attach();
      syncViewMode();
      syncSplit();
    }
    return {
      update() {
        draw();
        if (!disposed && group && live(session)) syncSummary();
      },
      cleanup: teardown,
    };
  };
})();
