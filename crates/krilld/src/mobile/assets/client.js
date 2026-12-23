(() => {
  const M = (globalThis.KrillMobile ||= {}),
    C = MkCrypto,
    decode = new TextDecoder(),
    FEATURES = (1n << 64n) - 1n,
    v = (value) => {
      let n = BigInt(value),
        out = [];
      do {
        let b = Number(n & 127n);
        ((n >>= 7n), out.push(b | (n ? 128 : 0)));
      } while (n);
      return Uint8Array.from(out);
    },
    text = (s) => {
      const bytes = C.enc.encode(s);
      return C.concat(v(bytes.length), bytes);
    },
    frame = (kind, body) => {
      const h = new Uint8Array(5);
      return (
        new DataView(h.buffer).setUint32(0, body.length + 1, !0),
        (h[4] = kind),
        C.concat(h, body)
      );
    },
    reader = (bytes) => {
      let at = 0;
      return {
        u() {
          let n = 0n,
            shift = 0n;
          for (let i = 0; i < 10; i++) {
            if (at >= bytes.length) throw Error("Truncated response");
            const b = bytes[at++];
            if (((n |= BigInt(b & 127) << shift), !(b & 128))) return n;
            shift += 7n;
          }
          throw Error("Invalid response");
        },
        text() {
          const n = Number(this.u());
          if (n > bytes.length - at) throw Error("Truncated response");
          const s = decode.decode(bytes.slice(at, at + n));
          return ((at += n), s);
        },
      };
    },
    // Mobile clients prove their paired device key to krilld. Google sessions
    // belong to the desktop host and must never gate a phone connection.
    relayFetch = (url, { isCurrent, ...options } = {}) =>
      fetch(url, { ...options, credentials: "omit" });
  function clearRelayReturn() {
    try {
      globalThis.sessionStorage?.removeItem("krill-relay-return");
    } catch {}
  }
  function directSocket(value) {
    const origin = new URL(value),
      loopback =
        origin.hostname === "localhost" ||
        origin.hostname === "[::1]" ||
        /^127\./.test(origin.hostname);
    if (loopback && origin.hostname !== location.hostname)
      throw Error(
        "Saved desktop address points to this phone. Scan a Tailscale QR code from desktop Settings → Mobile.",
      );
    if (location.protocol === "https:" && origin.protocol !== "https:")
      throw Error(
        "Open the Tailscale QR code directly to use the private-network backup.",
      );
    return `${origin.protocol === "https:" ? "wss:" : "ws:"}//${origin.host}/ws`;
  }
  const validHostId = (value) => typeof value === "string" && /^[0-9a-f]{32}$/.test(value);
  const validHash = (value) => typeof value === "string" && /^[0-9a-f]{16}$/.test(value);
  function secureDirect(value) {
    if (typeof value !== "string") return null;
    try {
      const u = new URL(value.includes("://") ? value : "https://" + value);
      return u.protocol === "https:" && !u.username && !u.password &&
        u.pathname === "/" && !u.search && !u.hash &&
        /^[a-z0-9.-]+\.ts\.net$/.test(u.hostname) ? u.origin : null;
    } catch { return null; }
  }
  function manifestPatch(host, reply, provenUrl) {
    const desktop = reply.desktop;
    if (!desktop) return {};
    if (!validHostId(desktop.host_id) || host.host_id && host.host_id !== desktop.host_id)
      throw Error("Desktop identity changed.");
    const routes = { ...host.routes };
    if (desktop.relay) {
      const u = new URL(desktop.relay.origin);
      if (!validHostId(desktop.relay.rid) || u.protocol !== "https:" ||
          u.username || u.password || u.pathname !== "/" || u.search || u.hash)
        throw Error("Invalid desktop relay address.");
      routes.relay = { origin: u.origin, rid: desktop.relay.rid };
    }
    if (desktop.tailscale) {
      const origin = secureDirect(desktop.tailscale.origin);
      if (!origin) throw Error("Invalid desktop Tailscale address.");
      routes.tailscale = { origin };
    }
    if (provenUrl) {
      const u = new URL(provenUrl), origin = u.origin.replace(/^wss:/, "https:"),
        relayId = /^\/r\/([0-9a-f]{32})$/.exec(u.pathname)?.[1];
      if (u.protocol === "wss:" && relayId && !routes.relay)
        routes.relay = { origin, rid: relayId };
      const direct = secureDirect(origin);
      if (u.protocol === "wss:" && u.pathname === "/ws" && direct && !routes.tailscale)
        routes.tailscale = { origin: direct };
    }
    return { host_id: desktop.host_id, routes, ...(routes.relay && { rid: routes.relay.rid, relay_origin: routes.relay.origin }) };
  }
  function routeUrls(host, hash) {
    const routes = [];
    const relay = host.routes?.relay || (validHostId(host.rid) && {
      origin: host.relay_origin || location.origin, rid: host.rid,
    });
    if (relay) {
      const u = new URL(relay.origin);
      routes.push({ kind: "relay", url: `${u.protocol === "https:" ? "wss:" : "ws:"}//${u.host}/r/${relay.rid}${validHash(hash) ? `?v=${hash}` : ""}` });
    }
    const direct = secureDirect(host.routes?.tailscale?.origin);
    if (direct) routes.push({ kind: "tailscale", url: directSocket(direct) });
    if (!host.fixed && !direct) routes.push({ kind: "direct", url: directSocket(host.origin || location.origin) });
    return routes;
  }
  function authenticateRouteOnce(url, credential) {
    return new Promise((resolve, reject) => {
      const probeClock = () => globalThis.performance?.now?.() ?? Date.now(),
        startedAt = probeClock(),
        socket = new WebSocket(url);
      socket.binaryType = "arraybuffer";
      let channel, finished = false, errorTimer = null;
      const finish = (error, reply) => {
        if (finished) return;
        finished = true;
        clearTimeout(timer);
        clearTimeout(errorTimer);
        socket.close();
        error ? reject(error) : resolve(reply);
      };
      const timer = setTimeout(() => finish(Object.assign(Error("Desktop route authentication timed out."), { transient: true })), 10000);
      // Let a trailing `close` event deliver its RFC 6455 close code (e.g. 1008) before falling back to generic error.
      socket.addEventListener("error", () => {
        if (!finished && !errorTimer) {
          errorTimer = setTimeout(() => finish(Object.assign(Error("Could not connect to desktop backup."), { transient: true })), 50);
        }
      });
      socket.addEventListener("close", (event) => {
        if (event.code === 1008) {
          finish(Object.assign(Error("Desktop rejected backup authentication. Keep the current connection and scan a fresh QR code."), { authenticationRejected: true }));
        } else if (event.code === 1013) {
          finish(Error("Connection temporarily limited. Wait before reconnecting."));
        } else {
          finish(Object.assign(Error("Could not connect to desktop backup."), { transient: true }));
        }
      });
      socket.addEventListener("message", (event) => {
        try {
          if (!channel) {
            const challenge = JSON.parse(event.data), nonce = crypto.getRandomValues(new Uint8Array(32));
            if (challenge.version !== 2) throw Error("Unsupported desktop protocol");
            channel = new C.Channel(C.sha256(C.unhex(credential.credential)), C.concat(C.unhex(challenge.challenge), nonce));
            socket.send(JSON.stringify({ token: null, device_id: credential.device_id, client_nonce: C.hex(nonce) }));
            socket.send(channel.seal(C.enc.encode('{"label":"Backup route"}')));
          } else {
            const parsed = JSON.parse(decode.decode(channel.open(event.data)));
            if (parsed && typeof parsed === "object") {
              Object.defineProperty(parsed, "probeMs", {
                value: Math.max(0, Math.round(probeClock() - startedAt)),
                configurable: true,
              });
            }
            finish(null, parsed);
          }
        } catch (error) {
          if (error?.message === "Authentication failed") error.authenticationRejected = true;
          finish(error);
        }
      });
    });
  }
  async function authenticateRoute(url, credential, { retries = 0 } = {}) {
    let lastError;
    for (let attempt = 0; attempt <= retries; attempt++) {
      try {
        return await authenticateRouteOnce(url, credential);
      } catch (error) {
        lastError = error;
        if (!error?.transient || attempt >= retries) throw error;
        await new Promise((resolve) => setTimeout(resolve, attempt === 0 ? 350 : 900));
      }
    }
    throw lastError;
  }
  function pairingToken(fragment) {
    const compact = fragment.get("p");
    if (compact === null) return fragment.get("pair");
    if (fragment.has("pair") || !/^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(compact)) return null;
    try {
      const bytes = C.unbase64(compact);
      return bytes.length === 32 ? C.hex(bytes) : null;
    } catch { return null; }
  }
  function bootstrap() {
    const match = /^\/m\/([0-9a-f]{16})\/$/.exec(location.pathname),
      fixed = !!match,
      hash = match?.[1];
    let returnedFragment = location.hash;
    try {
      const raw = globalThis.sessionStorage?.getItem("krill-relay-return"),
        saved2 = raw && JSON.parse(raw);
      saved2 &&
        saved2.path === location.pathname + location.search &&
        Date.now() - saved2.at < 6e5 &&
        ((returnedFragment = saved2.fragment),
        globalThis.sessionStorage.removeItem("krill-relay-return"));
    } catch {}
    const parameters = new URLSearchParams(location.search),
      fragment = new URLSearchParams(returnedFragment.slice(1)),
      ticket = pairingToken(fragment),
      secret = fragment.get("key"),
      STORE = "krill-mobile-v2",
      HOSTS = "krill-mobile-hosts-v1",
      REMOVED = "krill-mobile-removed-v1:",
      removalKey = (host) =>
        REMOVED +
        C.hex(
          C.sha256(
            C.enc.encode(
              JSON.stringify([host.id, host.device_id, host.credential]),
            ),
          ),
        ),
      removed = (host) => {
        try {
          return !!host && localStorage.getItem(removalKey(host)) === "1";
        } catch {
          return !1;
        }
      },
      validHost = (h) =>
        typeof h?.id == "string" &&
        typeof h.device_id == "string" &&
        typeof h.credential == "string";
    let saved, book;
    try {
      saved = JSON.parse(localStorage.getItem(STORE) || "null");
    } catch {
      saved = null;
    }
    try {
      book = JSON.parse(localStorage.getItem(HOSTS) || "null");
    } catch {}
    const hosts = Array.isArray(book?.hosts)
      ? book.hosts.filter((h) => validHost(h) && !removed(h))
      : [];
    let active = hosts.find((h) => h.id === book?.active) || hosts[0] || null;
    Array.isArray(book?.hosts) && (saved = active);
    const fragR = fragment.get("r"),
      fragValidR = validHostId(fragR),
      hint = fragment.get("h") || (fragValidR ? fragR : null),
      hinted = Boolean(
        (hint || fragValidR) &&
          [...hosts, saved].some(
            (host) =>
              host &&
              ((hint && host.host_id === hint) ||
                (fragValidR &&
                  (host.rid === fragR || host.routes?.relay?.rid === fragR))),
          ),
      ),
      invalidDirect = fragment.has("d") && !secureDirect(fragment.get("d")),
      pair =
        ticket && secret && !invalidDirect && !hinted && !(fragment.has("install") && saved?.credential)
          ? { ticket, secret }
          : null,
      sensitive = ["p", "pair", "key", "r", "d", "h", "install"],
      consumed = sensitive.some((key) => fragment.has(key));
    for (const key of [...sensitive, "auth"]) parameters.delete(key);
    history.replaceState(
      {},
      "",
      location.pathname +
        (parameters.size ? "?" + parameters : "") +
        (consumed ? "" : location.hash),
    );
    const initialRouteLink = ticket && secret && hinted && !invalidDirect && !fragment.has("install") ? location.origin + location.pathname + "#" + fragment : null;
    let credentials = pair ? null : saved,
      directOrigin = location.origin,
      destinationFixed = fixed,
      pairingPending = !!pair,
      replacementId = null;
    const hostId = (c) =>
      c.rid ? "relay:" + c.rid : "direct:" + (c.origin || location.origin);
    let updateHandler = null,
      updatePending = !1,
      updatePendingHash = null,
      updateCooldownHash = null,
      updateCooldownUntil = 0;
    const hostListeners = new Set();
    let storageFailed = !1;
    const persist = () => {
        try {
          const latest = JSON.parse(localStorage.getItem(HOSTS) || "null"),
            live = hosts.filter((h) => !removed(h));
          for (const host of latest?.hosts || [])
            validHost(host) &&
              !removed(host) &&
              !live.some((h) => h.id === host.id) &&
              live.push(host);
          (hosts.splice(0, hosts.length, ...live),
            localStorage.setItem(
              HOSTS,
              JSON.stringify({
                active: active && !removed(active) ? active.id : null,
                hosts,
              }),
            ),
            (storageFailed = !1));
        } catch {
          storageFailed = !0;
        }
      },
      stillSaved = (host) => {
        if (!host || removed(host)) return !1;
        try {
          const latest = JSON.parse(localStorage.getItem(HOSTS) || "null");
          if (Array.isArray(latest?.hosts))
            return latest.hosts.some(
              (h) =>
                h.id === host.id &&
                h.device_id === host.device_id &&
                h.credential === host.credential,
            );
        } catch {}
        return !0;
      };
    const validRid = (value) =>
        typeof value == "string" && /^[0-9a-f]{32}$/.test(value),
      prefersRelay = (host, id = host?.rid) =>
        host?.preferred_route === "tailscale" && host?.routes?.tailscale
          ? !1
          : validRid(id);
    if (
      (globalThis.addEventListener?.("storage", (event) => {
        if (pairingPending || (event.key !== null && event.key !== HOSTS))
          return;
        let book2;
        try {
          book2 = JSON.parse(localStorage.getItem(HOSTS) || "null");
        } catch {
          return;
        }
        const next = Array.isArray(book2?.hosts)
          ? book2.hosts.filter((h) => validHost(h) && !removed(h))
          : [];
        (hosts.splice(0, hosts.length, ...next),
          (active =
            hosts.find((h) => h.id === active?.id) ||
            hosts.find((h) => h.id === book2?.active) ||
            hosts[0] ||
            null),
          (saved = credentials = active),
          (rid = active?.rid),
          (directOrigin = active?.origin || location.origin),
          (destinationFixed = active?.fixed ?? fixed),
          (useRelay = prefersRelay(active, rid)));
        for (const fn of hostListeners) fn();
      }),
      saved && !active)
    ) {
      ((active = {
        ...saved,
        id: hostId(saved),
        origin: saved.origin || location.origin,
        fixed: saved.fixed ?? fixed,
        name: "Desktop",
      }),
        hosts.push(active));
      try {
        persist();
      } catch {}
    }
    (active &&
      ((directOrigin = active.origin || location.origin),
      (destinationFixed = active.fixed ?? fixed)),
      pair && ((directOrigin = location.origin), (destinationFixed = fixed)));
    let rid = pair ? fragment.get("r") : credentials?.rid;
    let pairingDirect = pair ? secureDirect(fragment.get("d")) : null;
    let useRelay = pair ? validRid(rid) : prefersRelay(saved, rid);
    const relayUrl = () =>
      `${new URL(credentials?.routes?.relay?.origin || credentials?.relay_origin || location.origin).origin.replace(/^http/, "ws")}/r/${rid}${validHash(hash) ? `?v=${hash}` : ""}`;
    return (
      navigator.serviceWorker?.register("/sw.js").catch(() => {}),
      {
        parameters,
        initialRouteLink,
        pairingError: (fragment.has("p") && !ticket || invalidDirect) ? "This pairing code is invalid. Scan a fresh QR code from desktop Settings → Mobile." : null,
        pair,
        get credentials() { return credentials; },
        fixed,
        replacing: !!(pair && saved),
        get storageFailed() {
          return storageFailed;
        },
        forHost(id) {
          const found = hosts.find((h) => h.id === id && stillSaved(h));
          if (!found) throw Error("Desktop is no longer saved.");
          const source = { ...found };
          let auth2 = { ...source },
            selectedRoute = null;
          const current = () => hosts.find((h) => h.id === id && stillSaved(h)),
            peerFixed = source.fixed ?? fixed,
            save = (patch) => {
              const host = current();
              if (
                !host ||
                host.device_id !== auth2.device_id ||
                host.credential !== auth2.credential
              )
                return !1;
              if (
                Object.entries(patch).every(
                  ([key, value]) => host[key] === value,
                )
              )
                return !0;
              if (
                (Object.assign(host, patch),
                (auth2 = { ...host }),
                active?.id === id)
              ) {
                active = saved = credentials = host;
                rid = host.routes?.relay?.rid || host.rid;
                try {
                  localStorage.setItem(STORE, JSON.stringify(host));
                } catch {
                  storageFailed = !0;
                }
              }
              return (persist(), !0);
            };
          return {
            get credentials() {
              return auth2;
            },
            socketUrl() {
              const host = current() || source,
                choices = routeUrls(host, hash);
              const selected = choices.find((r) => r.url === selectedRoute) ||
                choices.find((r) => r.kind === host.preferred_route) || choices[0];
              if (!selected) throw Error("Desktop address is unavailable.");
              selectedRoute = selected.url;
              return selectedRoute;
            },
            availableRoutes() {
              return routeUrls(current() || source, hash);
            },
            socketUrls() {
              const primary = this.socketUrl(),
                choices = routeUrls(current() || source, hash).map((r) => r.url);
              return [primary, ...choices.filter((u) => u !== primary)];
            },
            selectRoute(url) {
              const host = current();
              const chosen = host && routeUrls(host, hash).find((route) => route.url === url);
              if (!chosen) return false;
              selectedRoute = url;
              save({ preferred_route: chosen.kind });
              return true;
            },
            authenticated(reply) {
              if (reply.device_id && reply.device_id !== source.device_id)
                throw Error("Desktop identity changed.");
              if (reply.credential && reply.credential !== auth2.credential)
                throw Error("Desktop credential changed.");
              save({ ...manifestPatch(current() || source, reply, selectedRoute),
                auth_blocked: false,
                preferred_route: routeUrls(current() || source, hash).find((r) => r.url === selectedRoute)?.kind });
              return auth2;
            },
            setAuthBlocked(blocked) {
              save({ auth_blocked: !!blocked });
            },
            describeHost(info) {
              const patch = {};
              (info?.display_name && (patch.name = info.display_name),
                info?.platform && (patch.platform = info.platform),
                save(patch));
            },
            fallback(attempted) {
              const choices = routeUrls(current() || source, hash),
                at = choices.findIndex((route) => route.url === attempted);
              if (choices.length < 2 || at < 0) return false;
              selectedRoute = choices[(at + 1) % choices.length].url;
              return true;
            },
            async locate({
              isCurrent = () => !0,
              signal,
              diagnosticsTrace: trace,
            } = {}) {
              const host = current(), peerRid = host?.routes?.relay?.rid || host?.rid;
              if ((!peerFixed && !host?.routes?.relay) || !validRid(peerRid) || !isCurrent() || signal?.aborted) return !1;
              trace?.mark("discovery", { route: "relay" });
              let timedOut = false;
              const controller = new AbortController(),
                abort = () => controller.abort(),
                timeout = setTimeout(() => {
                  timedOut = true;
                  abort();
                }, 2500);
              (signal?.addEventListener("abort", abort, { once: !0 }),
                signal?.aborted && abort());
              try {
                const response = await relayFetch(
                  (current()?.routes?.relay?.origin || source.relay_origin || location.origin) + "/r/" + encodeURIComponent(peerRid),
                  { cache: "no-store", signal: controller.signal },
                );
                if (isCurrent() && !signal?.aborted) {
                  trace?.mark("discovery", { http_status: response.status });
                  if (!response.ok)
                    trace?.report("mobile_discovery_failed", {
                      reason:
                        response.status === 401 || response.status === 403
                          ? "auth_required"
                          : "http_error",
                      http_status: response.status,
                    });
                }
                if (
                  !response.ok ||
                  controller.signal.aborted ||
                  !isCurrent() ||
                  !current()
                )
                  return !1;
                const found2 = await response.json();
                if (controller.signal.aborted || !isCurrent()) return !1;
                typeof found2.hash == "string" &&
                  /^[0-9a-f]{16}$/.test(found2.hash) &&
                  (found2.url === "" || found2.relay) &&
                  !current()?.routes?.relay &&
                  !source.preferred_route &&
                  (source.preferred_route = "relay");
              } catch (error) {
                if (isCurrent() && !signal?.aborted)
                  trace?.report("mobile_discovery_failed", {
                    reason: timedOut
                      ? "timeout"
                      : navigator.onLine === false
                        ? "network_offline"
                        : "unknown",
                    ...M.diagnostics?.exception(error),
                  });
              } finally {
                (clearTimeout(timeout),
                  signal?.removeEventListener("abort", abort));
              }
              return !1;
            },
          };
        },
        onHostsChanged(fn) {
          return (hostListeners.add(fn), () => hostListeners.delete(fn));
        },
        reloadHosts() {
          let latest;
          try {
            latest = JSON.parse(localStorage.getItem(HOSTS) || "null");
          } catch {
            return !1;
          }
          const live = (
            Array.isArray(latest?.hosts) ? latest.hosts : []
          ).filter((h) => validHost(h) && !removed(h));
          hosts.splice(0, hosts.length, ...live);
          const next =
            hosts.find((h) => h.id === active?.id) ||
            hosts.find((h) => h.id === latest?.active) ||
            hosts[0] ||
            null;
          return (
            (active = saved = credentials = next),
            (rid = next?.rid),
            (directOrigin = next?.origin || location.origin),
            (destinationFixed = next?.fixed ?? fixed),
            (useRelay = prefersRelay(next, rid)),
            (updatePending = !1),
            !0
          );
        },
        profiles() {
          const tr = (s) => (M.i18n?.t ? M.i18n.t(s) : s);
          return hosts
            .filter((h) => !removed(h))
            .map((h) => ({
              id: h.id,
              name:
                h.alias ||
                (!h.name || h.name === "Desktop" ? tr("Desktop") : h.name),
              platform: h.platform,
              endpoint: h.fixed
                ? h.rid
                  ? tr("Relay") + " \xB7 " + h.rid.slice(0, 8)
                  : h.routes?.tailscale?.origin
                : h.origin,
              active: h.id === active?.id,
            }));
        },
        selectHost(id) {
          const host = hosts.find((h) => h.id === id && stillSaved(h));
          if (!host) throw Error("Desktop is no longer saved.");
          clearRelayReturn();
          ((updatePending = !1),
            (pairingPending = !1),
            (pairingDirect = null),
            (replacementId = null),
            (active = host),
            (saved = credentials = host),
            (rid = host.rid),
            (directOrigin = host.origin || location.origin),
            (destinationFixed = host.fixed ?? fixed),
            (useRelay = prefersRelay(host, rid)),
            persist());
          try {
            localStorage.setItem(STORE, JSON.stringify(host));
          } catch {
            storageFailed = !0;
          }
          return credentials;
        },
        renameHost(id, value) {
          const host = hosts.find((h) => h.id === id);
          if (!host) throw Error("Desktop is no longer saved.");
          const name = String(value).trim();
          if (!name || name.length > 80)
            throw Error("Enter a desktop name (1\u201380 characters).");
          const previous = host.alias;
          if (((host.alias = name), persist(), storageFailed))
            throw (
              previous === void 0 ? delete host.alias : (host.alias = previous),
              Error("Could not save desktop name.")
            );
        },
        forgetHost(id) {
          const at = hosts.findIndex((h) => h.id === id);
          if (at < 0) return;
          const selected = active?.id === id,
            remaining = hosts.filter((h) => h.id !== id && !removed(h)),
            next = selected ? remaining[0] || null : active,
            key = removalKey(hosts[at]);
          let oldBook, oldSaved, oldRemoved;
          try {
            ((oldBook = localStorage.getItem(HOSTS)),
              (oldSaved = localStorage.getItem(STORE)),
              (oldRemoved = localStorage.getItem(key)),
              localStorage.setItem(key, "1"),
              localStorage.setItem(
                HOSTS,
                JSON.stringify({ active: next?.id || null, hosts: remaining }),
              ),
              selected &&
                (next
                  ? localStorage.setItem(STORE, JSON.stringify(next))
                  : localStorage.removeItem(STORE)));
          } catch {
            try {
              (oldBook != null
                ? localStorage.setItem(HOSTS, oldBook)
                : localStorage.removeItem(HOSTS),
                oldSaved != null && localStorage.setItem(STORE, oldSaved),
                oldRemoved != null
                  ? localStorage.setItem(key, oldRemoved)
                  : localStorage.removeItem(key));
            } catch {}
            throw (
              (storageFailed = !0),
              Error("Could not remove desktop. Try again.")
            );
          }
          return (
            hosts.splice(at, 1),
            (storageFailed = !1),
            selected &&
              ((updatePending = !1),
              (active = saved = credentials = next),
              (rid = next?.rid),
              (directOrigin = next?.origin || location.origin),
              (destinationFixed = next?.fixed ?? fixed),
              (useRelay = prefersRelay(next, rid))),
            next?.id || null
          );
        },
        describeHost(host) {
          if (!stillSaved(active) || !credentials) return;
          let changed = !1;
          for (const [key, value] of [
            ["name", host?.display_name],
            ["platform", host?.platform],
          ])
            value &&
              active[key] !== value &&
              ((active[key] = value), (changed = !0));
          changed && persist();
        },
        restoreSaved() {
          return (
            clearRelayReturn(),
            (pairingPending = !1),
            (pairingDirect = null),
            (replacementId = null),
            (updatePending = !1),
            (credentials = saved),
            (directOrigin = active?.origin || location.origin),
            (destinationFixed = active?.fixed ?? fixed),
            (rid = saved?.rid),
            (useRelay = prefersRelay(saved, rid)),
            fixed &&
              /^[0-9a-f]{16}$/.test(saved?.hash || "") &&
              saved.hash !== hash &&
              (updateHandler
                ? updateHandler()
                : location.replace("/m/" + saved.hash + "/")),
            credentials
          );
        },
        socketUrl() {
          if (pairingPending && pairingDirect) return directSocket(pairingDirect);
          if (!pairingPending && credentials?.routes) {
            const choices = routeUrls(credentials, hash),
              selected = choices.find((r) => r.kind === (useRelay ? "relay" : "tailscale")) || choices[0];
            if (selected) return selected.url;
          }
          if (!destinationFixed) return directSocket(directOrigin);
          if (useRelay && validRid(rid)) return relayUrl();
          if (validRid(rid)) return relayUrl();
          throw Error("Scan a fresh QR code from desktop Settings → Mobile.");
        },
        socketUrls() {
          const primary = this.socketUrl();
          if (!pairingPending && credentials?.routes) {
            const choices = routeUrls(credentials, hash).map((r) => r.url);
            return [primary, ...choices.filter((u) => u !== primary)];
          }
          return [primary];
        },
        availableRoutes() {
          return !pairingPending && credentials ? routeUrls(credentials, hash) : [];
        },
        selectRoute(url) {
          if (pairingPending || !credentials?.routes) return false;
          const chosen = routeUrls(credentials, hash).find((r) => r.url === url);
          if (!chosen) return false;
          useRelay = chosen.kind === "relay";
          if (active && stillSaved(active)) {
            active.preferred_route = chosen.kind;
            saved = credentials = active;
            try {
              persist();
              localStorage.setItem(STORE, JSON.stringify(credentials));
            } catch {}
          }
          return true;
        },
        adopt(href) {
          const NOT =
            "Not a Krill pairing code. Scan the QR code in desktop Settings \u2192 Mobile.";
          let u;
          try {
            u = new URL(href);
          } catch {
            throw Error(NOT);
          }
          const f = new URLSearchParams(u.hash.slice(1)),
            ticket2 = pairingToken(f),
            secret2 = f.get("key"),
            version = /^\/m\/([0-9a-f]{16})\/?$/.exec(u.pathname)?.[1];
          if (
            !/^[0-9a-f]+$/.test(ticket2 || "") ||
            !secret2 ||
            !/^https?:$/.test(u.protocol) ||
            u.username ||
            u.password
          )
            throw Error(NOT);
          if (!fixed)
            return u.origin === location.origin
              ? {
                  ticket: ticket2,
                  secret: secret2,
                  use() {
                    ((pairingPending = !0),
                      (pairingDirect = null),
                      (replacementId = null),
                      (updatePending = !1),
                      (destinationFixed = !1),
                      (directOrigin = u.origin));
                  },
                }
              : null;
          if (u.protocol === "http:" && location.protocol === "https:")
            throw Error("This desktop code uses an older Tailscale address. Create a new Tailscale QR code in desktop Settings → Mobile.");
          if (
            (u.protocol === "https:" && !version && !f.has("r")) ||
            (u.origin === location.origin && version && version !== hash)
          )
            return null;
          const d = secureDirect(f.get("d")),
            r = f.get("r");
          if (f.has("d") && !d) throw Error(NOT);
          if (!validRid(r) && !d)
            throw Error(
              u.protocol === "http:"
                ? "This direct code cannot be opened here. Choose Relay server in desktop Settings \u2192 Mobile, then tap New QR code."
                : NOT,
            );
          const hint = f.get("h") || (validRid(r) ? r : null),
            existing = hosts.find(
              (host) =>
                (hint && host.host_id === hint) ||
                (validRid(r) &&
                  (host.rid === r || host.routes?.relay?.rid === r)),
            );
          const candidate = { rid: r, fixed: true, routes: d ? { tailscale: { origin: d } } : null };
          const route = d ? directSocket(d) : routeUrls(candidate, hash)[0]?.url;
          const alreadyHasRoute = Boolean(
            existing &&
              (d
                ? existing.routes?.tailscale?.origin === d
                : validRid(r) &&
                  (existing.routes?.relay?.rid === r || existing.rid === r)),
          );
          return {
            ticket: ticket2,
            secret: secret2,
            existingId: existing?.id,
            alreadyHasRoute,
            get routeUrl() { return route; },
            async attach() {
              if (!existing || !stillSaved(existing)) throw Error("Desktop is no longer saved.");
              const paired = { ...existing }, auth = await authenticateRoute(route, paired, { retries: 2 });
              if (auth.device_id !== paired.device_id || auth.credential ||
                  !auth.desktop || auth.desktop.host_id !== (paired.host_id || paired.rid))
                throw Error("Desktop identity changed.");
              const current = hosts.find((host) => host.id === paired.id && stillSaved(host));
              if (!current || current.device_id !== paired.device_id || current.credential !== paired.credential)
                throw Error("Desktop pairing changed. Scan the QR code again.");
              const patch = manifestPatch(current, auth, route);
              if (d) patch.routes = { ...patch.routes, tailscale: { origin: d } };
              else if (validRid(r)) {
                const origin = new URL(route).origin.replace(/^ws/, "http");
                patch.routes = { ...patch.routes, relay: { origin, rid: r } };
                patch.rid = r; patch.relay_origin = origin;
              }
              Object.assign(current, patch);
              persist();
              if (storageFailed) throw Error("Could not save desktop backup.");
              if (active?.id === current.id) {
                active = saved = credentials = current;
                rid = current.routes?.relay?.rid || current.rid;
                try { localStorage.setItem(STORE, JSON.stringify(current)); } catch { storageFailed = true; }
              }
              for (const fn of hostListeners) fn();
              return current.id;
            },
            use({ replace = false } = {}) {
              if (existing && !replace) throw Error("Authenticate this route with the saved pairing first.");
              replacementId = replace ? existing?.id : null;
              pairingDirect = d;
              ((pairingPending = !0),
                (updatePending = !1),
                (destinationFixed = !0),
                (rid = validRid(r) ? r : null),
                (useRelay = validRid(rid)));
            },
          };
        },
        authenticated(auth2) {
          if (
            (clearRelayReturn(),
            (credentials = auth2.credential ? auth2 : credentials),
            destinationFixed &&
              (credentials = {
                ...credentials,
                rid,
                hash,
                preferred_route: useRelay
                  ? "relay"
                  : credentials?.routes?.tailscale
                    ? "tailscale"
                    : null,
              }),
            !credentials)
          )
            return null;
          const patch = manifestPatch(credentials, auth2, this.socketUrl()),
            daemonId = patch.host_id,
            matching = daemonId && hosts.find((h) => h.host_id === daemonId),
            id =
              replacementId ||
              (!pairingPending && active ? active.id : matching?.id) ||
              (patch.rid || credentials.rid
                ? "relay:" + (patch.rid || credentials.rid)
                : pairingDirect
                  ? "direct:" + pairingDirect
                  : daemonId
                    ? "host:" + daemonId
                    : hostId({ ...credentials, origin: directOrigin })),
            existing = hosts.find((h) => h.id === id);
          if (pairingPending && pairingDirect && !patch.routes?.relay) {
            patch.rid = null;
            patch.relay_origin = null;
          }
          if (replacementId && auth2.desktop && auth2.desktop.host_id !== (existing?.host_id || existing?.rid))
            throw Error("Desktop identity changed.");
          if (existing && !replacementId && (existing.device_id !== credentials.device_id || existing.credential !== credentials.credential))
            throw Error("Desktop is already saved. Add this route using its saved credential.");
          if (
            ((active = {
              ...existing,
              ...credentials,
              ...patch,
              id,
              origin: directOrigin,
              fixed: destinationFixed,
              ...(pairingPending && pairingDirect && { preferred_route: "tailscale", routes: { ...patch.routes, tailscale: { origin: pairingDirect } } }),
              name: existing?.name || "Desktop",
              auth_blocked: false,
            }),
            existing
              ? (hosts[hosts.indexOf(existing)] = active)
              : hosts.push(active),
            removed(active))
          )
            throw Error("Desktop is no longer saved.");
          ((saved = credentials = active),
            (rid = active.rid),
            (useRelay = prefersRelay(active, rid)),
            persist());
          try {
            localStorage.setItem(STORE, JSON.stringify(credentials));
          } catch {
            storageFailed = !0;
          }
          return (
            (pairingPending = !1),
            (pairingDirect = null),
            (replacementId = null),
            credentials
          );
        },
        setAuthBlocked(blocked) {
          if (!active) return;
          active.auth_blocked = !!blocked;
          saved = credentials = active;
          persist();
          try {
            localStorage.setItem(STORE, JSON.stringify(active));
          } catch {
            storageFailed = !0;
          }
        },
        fallback(attempted) {
          if (credentials?.routes?.tailscale && credentials?.routes?.relay) {
            useRelay = !attempted.includes("/r/");
            return true;
          }
          if (destinationFixed)
            try {
              attempted === this.socketUrl() &&
                !useRelay &&
                validRid(rid) &&
                (useRelay = !0);
            } catch {}
        },
        setUpdateHandler(handler) {
          updateHandler = handler;
        },
        get updatePending() {
          return updatePending;
        },
        clearUpdatePending(cooldown = !1) {
          updatePending = !1;
          if (cooldown && updatePendingHash) {
            updateCooldownHash = updatePendingHash;
            updateCooldownUntil = Date.now() + 30e3;
          }
          updatePendingHash = null;
        },
        updateIdentity() {
          return fixed && destinationFixed && credentials && active
            ? JSON.stringify([active.id, credentials.device_id, rid])
            : null;
        },
        async probeUpdate({ signal } = {}) {
          const identity = this.updateIdentity();
          if (!identity || !validRid(rid)) return null;
          const controller = new AbortController(),
            abort = () => controller.abort(),
            timeout = setTimeout(abort, 5e3);
          if (signal?.aborted) return (clearTimeout(timeout), null);
          signal?.addEventListener("abort", abort, { once: !0 });
          try {
            const response = await relayFetch("/r/" + encodeURIComponent(rid), {
              cache: "no-store",
              signal: controller.signal,
            });
            if (
              !response.ok ||
              controller.signal.aborted ||
              identity !== this.updateIdentity()
            )
              return null;
            const found = await response.json();
            return controller.signal.aborted ||
              identity !== this.updateIdentity() ||
              typeof found.hash != "string" ||
              !/^[0-9a-f]{16}$/.test(found.hash) ||
              !(found.url === "" || found.relay)
              ? null
              : { identity, hash: found.hash, rid };
          } finally {
            (clearTimeout(timeout),
              signal?.removeEventListener("abort", abort));
          }
        },
        commitUpdate(found) {
          if (
            found.identity !== this.updateIdentity() ||
            found.rid !== rid ||
            !/^[0-9a-f]{16}$/.test(found.hash)
          )
            return !1;
          let oldBook, oldSaved, writtenBook, writtenSaved;
          try {
            ((oldBook = localStorage.getItem(HOSTS)),
              (oldSaved = localStorage.getItem(STORE)));
            const book2 = JSON.parse(oldBook || "null"),
              stored = JSON.parse(oldSaved || "null"),
              latest = book2?.hosts?.find((h) => h.id === active.id);
            if (
              book2?.active !== active.id ||
              latest?.device_id !== credentials.device_id ||
              latest?.credential !== credentials.credential ||
              stored?.device_id !== credentials.device_id ||
              stored?.credential !== credentials.credential
            )
              return !1;
            const next = { ...latest, hash: found.hash, rid },
              nextHosts = book2.hosts.map((h) =>
                h.id === active.id ? next : h,
              ),
              bookText = JSON.stringify({
                ...book2,
                active: next.id,
                hosts: nextHosts,
              }),
              savedText = JSON.stringify(next);
            if (
              localStorage.getItem(HOSTS) !== oldBook ||
              localStorage.getItem(STORE) !== oldSaved
            )
              return !1;
            if (
              ((writtenBook = bookText),
              localStorage.setItem(HOSTS, bookText),
              (writtenSaved = savedText),
              localStorage.setItem(STORE, savedText),
              localStorage.getItem(HOSTS) !== bookText ||
                localStorage.getItem(STORE) !== savedText)
            )
              throw Error("Update destination not saved");
            return (
              hosts.splice(0, hosts.length, ...nextHosts),
              (active = saved = credentials = next),
              (useRelay = prefersRelay(next, rid)),
              (storageFailed = !1),
              !0
            );
          } catch {
            storageFailed = !0;
            try {
              (oldBook != null &&
                localStorage.getItem(HOSTS) === writtenBook &&
                localStorage.setItem(HOSTS, oldBook),
                oldSaved != null &&
                  localStorage.getItem(STORE) === writtenSaved &&
                  localStorage.setItem(STORE, oldSaved));
            } catch {}
            return !1;
          }
        },
        async locate({
          isCurrent = () => !0,
          signal,
          diagnosticsTrace: trace,
        } = {}) {
          if (pairingPending || !destinationFixed || !validRid(rid)) return !1;
          let timedOut = false;
          const requestRid = rid,
            controller = new AbortController(),
            abort = () => controller.abort(),
            current = () =>
              !controller.signal.aborted &&
              !signal?.aborted &&
              isCurrent() &&
              rid === requestRid;
          if (!current()) return !1;
          trace?.mark("discovery", { route: "relay" });
          signal?.addEventListener("abort", abort, { once: !0 });
          const timeout = setTimeout(() => {
            timedOut = true;
            abort();
          }, 2500);
          try {
            const response = await relayFetch(
              "/r/" + encodeURIComponent(requestRid),
              { cache: "no-store", signal: controller.signal },
            );
            if (!current()) return !1;
            trace?.mark("discovery", { http_status: response.status });
            if (!response.ok)
              trace?.report("mobile_discovery_failed", {
                reason:
                  response.status === 401 || response.status === 403
                    ? "auth_required"
                    : "http_error",
                http_status: response.status,
              });
            if (response.ok) {
              const found = await response.json();
              if (!current()) return !1;
              if (
                typeof found.hash == "string" &&
                /^[0-9a-f]{16}$/.test(found.hash) &&
                (found.url === "" || found.relay)
              ) {
                useRelay = !0;
                if (found.hash !== hash && updateHandler && !pairingPending && credentials) {
                  if (found.hash === updateCooldownHash && Date.now() < updateCooldownUntil)
                    return !1;
                  return ((updatePending = !0), (updatePendingHash = found.hash), updateHandler(), !1);
                }
                if (
                  (credentials &&
                    stillSaved(active) &&
                    ((credentials = {
                      ...credentials,
                      rid,
                      hash: found.hash,
                    }),
                    active &&
                      (Object.assign(active, credentials),
                      (saved = active),
                      persist()),
                    localStorage.setItem(STORE, JSON.stringify(credentials))),
                  found.hash !== hash && !pairingPending)
                )
                  return (
                    location.replace(
                      "/m/" +
                        found.hash +
                        "/" +
                        location.search +
                        location.hash,
                    ),
                    !0
                  );
              }
            }
          } catch (error) {
            if (isCurrent() && !signal?.aborted)
              trace?.report("mobile_discovery_failed", {
                reason: timedOut
                  ? "timeout"
                  : navigator.onLine === false
                    ? "network_offline"
                    : "unknown",
                ...M.diagnostics?.exception(error),
              });
          } finally {
            (clearTimeout(timeout),
              signal?.removeEventListener("abort", abort));
          }
          return !1;
        },
      }
    );
  }
  M.transport = {
    bootstrap,
    pool({ endpoint, onChange = () => {}, onChatPush, create } = {}) {
      const entries = new Map(),
        cache = M.storage?.create();
      let closed = !1;
      const removeEntry = (entry, forget = !1) => {
          (entry.cache?.close(),
            entry.transport.close(),
            forget && cache?.removeHost(entry.id));
        },
        notify = (entry) => {
          !closed && entries.get(entry.id) === entry && onChange(entry);
        },
        api = {
          sync() {
            if (closed) return;
            const profiles = endpoint.profiles(),
              live = new Set(profiles.map((h) => h.id));
            for (const [id, entry] of entries)
              live.has(id) || (entries.delete(id), removeEntry(entry, !0));
            for (const profile of profiles) {
              const peer = endpoint.forHost(profile.id),
                auth = peer.credentials,
                key = JSON.stringify([auth.device_id, auth.credential]);
              let entry = entries.get(profile.id);
              if (entry?.key === key) {
                entry.profile = profile;
                continue;
              }
              (entry && (entries.delete(profile.id), removeEntry(entry, !0)),
                (entry = {
                  id: profile.id,
                  key,
                  profile,
                  endpoint: peer,
                  snapshot: null,
                  cached: !1,
                  cache: cache?.bind(profile.id, auth),
                  connection: {
                    phase: "connecting",
                    message: "Connecting\u2026",
                  },
                  transport: null,
                }),
                entries.set(profile.id, entry));
              const cached = entry.cache?.peek();
              (cached
                ? ((entry.snapshot = cached), (entry.cached = !0))
                : entry.cache?.hydrate().then((data) => {
                    data &&
                      entries.get(entry.id) === entry &&
                      (!entry.snapshot || entry.cached) &&
                      ((entry.snapshot = data),
                      (entry.cached = !0),
                      notify(entry));
                  }),
                (entry.transport = (create || M.transport.create)({
                  endpoint: peer,
                  credentials: auth,
                  warmTerminal: !1,
                  onAuthenticated: () => notify(entry),
                  onSnapshot: (data) => {
                    if (entries.get(entry.id) !== entry) return;
                    const current = peer.credentials,
                      nextKey = JSON.stringify([
                        current.device_id,
                        current.credential,
                      ]);
                    ((!entry.cache || entry.key !== nextKey) &&
                      (entry.cache?.close(),
                      (entry.cache = cache?.bind(entry.id, current)),
                      (entry.key = nextKey)),
                      (entry.snapshot = data),
                      (entry.cached = !1),
                      entry.cache?.write(data),
                      peer.describeHost(data.host),
                      notify(entry));
                  },
                  onChatPush: (payload) => {
                    !closed &&
                      entries.get(entry.id) === entry &&
                      onChatPush?.(entry, payload);
                  },
                  onStatus: (status) => {
                    ((entry.connection = status),
                      status.blocked &&
                        (entry.cache?.remove(),
                        M.botsCache?.clearHost?.(entry.id),
                        (entry.cache = null),
                        (entry.snapshot = null),
                        (entry.cached = !1)),
                      notify(entry));
                  },
                  onError: () => notify(entry),
                })),
                entry.transport.connect());
            }
          },
          get: (id) => entries.get(id),
          entries: () => [...entries.values()],
          owns: (transport) =>
            [...entries.values()].some((e) => e.transport === transport),
          resume(stale) {
            for (const entry of entries.values()) entry.transport.resume(stale);
          },
          get updateBusy() {
            return [...entries.values()].some((e) => e.transport.updateBusy);
          },
          close() {
            ((closed = !0), unsubscribe?.());
            for (const entry of entries.values()) removeEntry(entry);
            (entries.clear(), cache?.close());
          },
        },
        unsubscribe = cache?.onInvalidate((host, keep) => {
          const entry = entries.get(host);
          entry &&
            entry.cache?.scope !== keep &&
            (entry.cache?.close(),
            M.botsCache?.clearHost?.(host),
            (entry.cache = null),
            (entry.snapshot = null),
            (entry.cached = !1),
            notify(entry));
        });
      return api;
    },
    create(options) {
      let diagnosticsTrace;
      let pendingRpc = 0,
        uncertainMutation = false,
        armed = 0,
        rev = 0,
        heard = 0,
        received = 0,
        visibleAt = 0,
        denied = -1;
      const latestReads = new Map(),
        isRead = (request) =>
          [
            "snapshot",
            "chat_poll",
            "chat_subscribe",
            "chat_unsubscribe",
            "chat_composer",
            "git",
            "accounts",
            "drop_list",
            "drop_get",
            "media.image_read",
            "orchestration",
            "command_catalog",
            "mention_files",
            "composer_models",
            "bots.list",
            "bots.hub",
            "bots.workspace",
            "bots.todo",
            "bots.avatars.read",
            "bots.templates",
            "bots.models",
            "bots.upcoming",
            "bots.items",
            "bots.sessions.list",
            "bots.access.list",
            "bots.connectors.status",
            "bots.folders.list",
            "bots.events.list",
            "bots.tools.list",
            "bots.groups.list",
            "bots.groups.read",
            "bots.suggestions.list",
            "bots.avatar.read",
            "repo_icons.read",
            "bots.soul.get",
            "bots.memory.get",
            "bots.memory.history",
            "bots.memory.topics.list",
            "bots.memory.topics.get",
            "bots.memory.tidy.status",
            "bots.offers.list",
            "voice.status",
            "voice.config_get",
            "voice.warm",
          ].includes(request?.action),
        LONG_RPC_ACTIONS = new Set([
          "handoff",
          "create_workspace",
          "voice.transcribe",
          "voice.stream_finish",
          "composer_models",
          "set_model",
          "set_effort",
          "bots.models",
          "bots.look_around",
          "prompt",
          "bots.chat.open",
          "bots.chat.regenerate_title",
          "bots.suggestions.start",
          "bots.item.answer",
          "bots.item.update",
          "bots.reply",
          "bots.groups.send",
          "bots.schedule.run",
          "bots.connectors.test",
          "bots.connectors.reload",
          "bots.connectors.configure",
          "bots.memory.tidy",
        ]),
        EXTRA_LONG_RPC_ACTIONS = new Set(["bots.groups.send"]),
        rpcDeadline = (request, probe) =>
          probe
            ? PROBE_DEADLINE
            : EXTRA_LONG_RPC_ACTIONS.has(request?.action)
              ? 120e3
              : LONG_RPC_ACTIONS.has(request?.action)
                ? 45e3
                : 15e3;
      let credentials = options.credentials,
        pair = options.pair,
        socket,
        channel,
        generation = 0,
        connected = !1,
        connecting = !1,
        stopped = !1,
        failed,
        queue = [],
        waiters = [],
        serial = Promise.resolve(),
        mutationBarrier = Promise.resolve(),
        refreshing,
        timer,
        retryTimer,
        resumeTimer,
        connectController,
        warm = null,
        terminalSockets = new Set(),
        terminalActive = options.warmTerminal !== !1,
        timing = null,
        retryDelay = 1e3,
        last = null,
        retryNotBefore = 0,
        authBlocked = !pair && !!credentials?.auth_blocked,
        retryCount = 0,
        nextRetryAt = 0,
        upgradeTimer = null,
        upgradeRetryTimer = null,
        upgradeGen = 0,
        upgradeDelay = 15000,
        upgradeCooldownUntil = 0,
        upgradeCutoverPending = !1,
        lastUpgradeProbeMs = 0,
        manualRelayPin = !1,
        pendingUpgradeUrl = null,
        routeAlternative = false,
        explicitRouteUrl = null;
      const WARM_MAX_AGE = 45000,
        AUTH_INTERRUPTED_TTL = 300000,
        rejectedRoutes = new Set(),
        authInterruptedRoutes = new Map(),
        routeListeners = new Set(),
        isAuthInterrupted = (url) => {
          const at = authInterruptedRoutes.get(url);
          if (at === undefined) return false;
          if (Date.now() - at >= AUTH_INTERRUPTED_TTL) {
            authInterruptedRoutes.delete(url);
            return false;
          }
          return true;
        };
      const socketUrl = () =>
          options.endpoint ? options.endpoint.socketUrl() : options.url,
        clock = () => globalThis.performance?.now?.() ?? Date.now(),
        mark = (name) => {
          timing && (timing[name] = Math.max(0, clock() - timing.started));
        },
        timings = () =>
          timing
            ? Object.fromEntries(
                Object.entries(timing).filter(([key]) => key !== "started"),
              )
            : null;
      let state = {
        phase: "disconnected",
        message: "",
        generation,
        retryAt: 0,
        blocked: !1,
        route: null,
      };
      const status = (phase, message) => {
        ((state = {
          phase,
          message,
          generation,
          retryAt: Math.max(retryNotBefore, nextRetryAt),
          retryCount,
          blocked: authBlocked,
          route: timing?.route || null,
          timings: timings(),
        }),
          options.onStatus?.(state));
      };
      const transportClosed = (message) =>
        Object.assign(Error(message), {
          transport: !0,
          diagnosticReason: "websocket_closed",
        });
      // iOS freezes a hidden home-screen app, so time spent hidden measured the freeze, not the desktop:
      // the request gets `ms` of visible time, counted from its start or from the page's last return.
      // A frozen page also fires timers late, possibly before visibilitychange runs; that earns one fresh window.
      function deadline(operation, ms, message, current = generation) {
        let timeout;
        return Promise.race([
          operation,
          new Promise((_, reject) => {
            const started = Date.now();
            let late = false;
            const arm = (wait) => {
              const due = Date.now() + wait;
              timeout = setTimeout(() => {
                const now = Date.now();
                if (globalThis.document?.hidden) return arm(ms);
                if (now - due > 1000 && !late) return ((late = true), arm(ms));
                const left = Math.max(started, visibleAt) + ms - now;
                if (left > 0) return arm(left);
                expire();
              }, wait);
            };
            const expire = () => {
              const error = Error(message);
              error.diagnosticReason = "timeout";
              ((error.transport = !0),
                reject(error),
                current === generation && disconnect(error));
            };
            arm(ms);
          }),
        ]).finally(() => clearTimeout(timeout));
      }
      function connectDeadline(current, run, stageMs = 20000, capMs = 60000) {
        let timeout, rejectDeadline;
        let stageStarted = Date.now(),
          stageWait = stageMs,
          late = false,
          capStarted = stageStarted;
        const expired = new Promise((_, reject) => {
            rejectDeadline = reject;
          }),
          expire = () => {
            const error = Error(
              "Connection timed out. Pending actions were not resent.",
            );
            error.diagnosticReason = "timeout";
            ((error.transport = !0),
              rejectDeadline(error),
              current === generation && disconnect(error));
          },
          arm = (wait) => {
            clearTimeout(timeout);
            const due = Date.now() + wait;
            timeout = setTimeout(() => {
              const now = Date.now();
              if (globalThis.document?.hidden) {
                capStarted += Math.max(0, now - stageStarted);
                stageStarted = now;
                return arm(stageWait);
              }
              if (now - due > 1000 && !late) {
                late = true;
                capStarted += now - due;
                return arm(stageWait);
              }
              if (visibleAt > stageStarted) {
                capStarted += visibleAt - stageStarted;
                stageStarted = visibleAt;
              }
              const left = Math.max(stageStarted, visibleAt) + stageWait - now;
              if (left > 0) return arm(left);
              expire();
            }, wait);
          };
        arm(stageWait);
        return Promise.race([
          run(() => {
            const now = Date.now();
            if (visibleAt > stageStarted) capStarted += visibleAt - stageStarted;
            const visibleElapsed = Math.max(0, now - capStarted);
            stageStarted = now;
            late = false;
            stageWait = Math.min(stageMs, Math.max(5000, capMs - visibleElapsed));
            arm(stageWait);
          }),
          expired,
        ]).finally(() => clearTimeout(timeout));
      }
      const next = () =>
        queue.length
          ? Promise.resolve(queue.shift())
          : failed
            ? Promise.reject(failed)
            : new Promise((resolve, reject) =>
                waiters.push({ resolve, reject }),
              );
      const send = (bytes) => socket.send(channel.seal(bytes));
      const plain = next;
      function clearWarm(close = false) {
        if (!warm) return;
        const w = warm;
        if (((warm = null), w.cleanup(), close))
          try {
            w.socket.close();
          } catch {}
      }
      function warmTerminal(force = !1) {
        if (
          (!force && (!terminalActive || options.warmTerminal === !1)) ||
          !connected ||
          !credentials ||
          stopped ||
          warm
        )
          return;
        let ws;
        try {
          ws = new WebSocket(socketUrl());
        } catch {
          return;
        }
        ws.binaryType = "arraybuffer";
        const messages = [],
          auth = credentials,
          onOpen = () => {
            if (warm?.socket === ws) warm.lastActivity = Date.now();
          },
          onMessage = (e) => {
            if (warm?.socket === ws) {
              warm.lastActivity = Date.now();
              if (!warm.channel) {
                try {
                  const challenge = JSON.parse(e.data),
                    nonce = crypto.getRandomValues(new Uint8Array(32));
                  if (challenge.version !== 2)
                    throw Error("Unsupported terminal protocol");
                  const ch = new C.Channel(
                    C.sha256(C.unhex(auth.credential)),
                    C.concat(C.unhex(challenge.challenge), nonce),
                  );
                  (ws.send(
                    JSON.stringify({
                      device_id: auth.device_id,
                      token: null,
                      client_nonce: C.hex(nonce),
                    }),
                  ),
                    ws.send(ch.seal(C.enc.encode('{"label":"Live terminal"}'))),
                    ws.send(
                      ch.seal(
                        frame(
                          2,
                          C.concat(
                            v(1),
                            v(1),
                            v((1n << 56n) | (1n << 24n) | 1n | 4n | 512n | 4096n | 8192n),
                            v(0),
                            text("krill-mobile-grid"),
                          ),
                        ),
                      ),
                    ),
                    (warm.channel = ch));
                } catch {
                  clearWarm(!0);
                }
                return;
              }
              messages.push(e.data);
            }
          },
          onEnd = () => {
            (warm?.socket === ws && (warm = null), cleanup());
          },
          cleanup = () => {
            (ws.removeEventListener?.("open", onOpen),
              ws.removeEventListener?.("message", onMessage),
              ws.removeEventListener?.("close", onEnd),
              ws.removeEventListener?.("error", onEnd));
          };
        (ws.addEventListener("open", onOpen),
          ws.addEventListener("message", onMessage),
          ws.addEventListener("close", onEnd),
          ws.addEventListener("error", onEnd),
          (warm = {
            socket: ws,
            credentials: auth,
            channel: null,
            messages,
            lastActivity: Date.now(),
            cleanup,
          }));
      }
      function retry(delay = retryDelay) {
        if ((clearTimeout(retryTimer), (retryTimer = null), options.endpoint?.updatePending)) {
          nextRetryAt = 0;
          return;
        }
        if (stopped || authBlocked || (!credentials && !pair)) return;
        const wait = Math.max(delay, retryNotBefore - Date.now());
        nextRetryAt = Date.now() + wait;
        status(
          "disconnected",
          retryNotBefore > Date.now()
            ? "Connection temporarily limited. Wait before reconnecting."
            : failed?.message || "Reconnecting…",
        );
        retryTimer = setTimeout(() => {
          retryTimer = null;
          nextRetryAt = 0;
          connect();
        }, wait);
        retryDelay = Math.min(retryDelay * 2, 8000);
      }
      function disconnect(error, fallback = true) {
        if (failed) return;
        const wasConnected = connected;
        const switched =
          wasConnected &&
          fallback &&
          !routeAlternative &&
          Boolean(options.endpoint?.fallback?.(socket?.url || socketUrl()));
        ((failed = error),
          (connected = !1),
          clearTimeout(timer),
          clearTimeout(resumeTimer),
          (resumeTimer = null),
          cancelTailscaleUpgrade(),
          clearWarm(!0));
        for (const terminal of terminalSockets) terminal.close();
        terminalSockets.clear();
        for (const w of waiters.splice(0)) w.reject(error);
        const initialDelay = wasConnected
          ? switched
            ? 0
            : Number.isFinite(error?.retryDelayMs)
              ? error.retryDelayMs
              : 0
          : retryDelay;
        (status("disconnected", error.message),
          socket?.close(),
          connecting || retry(initialDelay));
      }
      const ask = (request) =>
        send(frame(69, C.concat(v(7), text(JSON.stringify(request)))));
      async function answer(current) {
        const bytes = await plain();
        if (current !== generation)
          throw transportClosed("Disconnected. Pending actions were not resent.");
        if (bytes[4] !== 101) {
          const error = Object.assign(Error("Unexpected daemon response"), {
            diagnosticReason: "protocol_error",
          });
          disconnect(error);
          throw error;
        }
        const r = reader(bytes.slice(5)),
          kind = Number(r.u());
        if (kind === 4)
          throw Object.assign(Error(r.text()), { definitive: !0 });
        if (kind !== 6)
          throw Object.assign(Error("Update the desktop for mobile workflows"), {
            definitive: !0,
          });
        const reply = JSON.parse(r.text());
        if (!reply.ok)
          throw Object.assign(Error(reply.error), {
            definitive: !0,
            ...(reply.code !== undefined ? { code: reply.code } : {}),
            ...(reply.data !== undefined ? { data: reply.data } : {}),
          });
        return reply.data;
      }
      // A read that loses its socket waits for the next connection and is asked once more there.
      // Mutations are never resent: their delivery is unknown.
      const reconnectWaiters = new Set();
      function failReconnectWaiters() {
        for (const cancel of [...reconnectWaiters]) cancel();
        reconnectWaiters.clear();
      }
      function reconnected() {
        return new Promise((resolve, reject) => {
          if (connected) return resolve();
          if (stopped || authBlocked) return reject();
          const done = () => {
            (clearTimeout(timeout),
              routeListeners.delete(done),
              reconnectWaiters.delete(fail),
              resolve());
          };
          const fail = () => {
            (clearTimeout(timeout),
              routeListeners.delete(done),
              reconnectWaiters.delete(fail),
              reject());
          };
          const timeout = setTimeout(fail, 20e3);
          routeListeners.add(done);
          reconnectWaiters.add(fail);
        });
      }
      function rpc(request, latest, probe = !1, retried = !1) {
        const current = generation,
          silent = !!probe,
          mutation = !isRead(request);
        let rpcStarted = Date.now(),
          submitted = !1;
        pendingRpc++;
        const surface = (error, report) => {
          report &&
            submitted &&
            !silent &&
            !error.definitive &&
            diagnosticsTrace?.report("mobile_rpc_failed", {
              phase: "rpc",
              elapsed_ms: Math.min(
                300000,
                Math.max(0, Date.now() - rpcStarted),
              ),
              reason:
                error.diagnosticReason ||
                (error.transport ? "websocket_closed" : "protocol_error"),
              ...M.diagnostics?.exception(error),
            });
          mutation && submitted && !error.definitive && (uncertainMutation = !0);
          return error;
        };
        // Fast reads pipeline in FIFO order while mutations, snapshots, probes, coalesced and long RPCs serialize.
        const canPipeline =
          !mutation &&
          !silent &&
          !latest &&
          request?.action !== "snapshot" &&
          !LONG_RPC_ACTIONS.has(request?.action);
        const gate = canPipeline ? mutationBarrier : serial;
        const operation = gate.then(() => {
          if (!connected || current !== generation)
            throw transportClosed("Disconnected. The action was not resent.");
          rpcStarted = Date.now();
          latest && ((latest.submitted = !0), (request = latest.request));
          ask(request);
          submitted = !0;
          return deadline(
            answer(current),
            rpcDeadline(request, probe),
            mutation
              ? "Desktop response timed out. The result may be unknown; pending actions were not resent."
              : "Disconnected. Reconnecting\u2026",
            current,
          );
        });
        const settled = operation.catch(() => {});
        if (canPipeline) {
          serial = Promise.all([serial, settled]).then(() => {});
        } else {
          serial = settled;
          mutationBarrier = settled;
        }
        return operation
            .catch((error) => {
              if (
                !silent &&
                !mutation &&
                !retried &&
                !error.definitive &&
                error.diagnosticReason !== "protocol_error" &&
                !stopped &&
                !authBlocked &&
                (!connected || current !== generation)
              )
                return reconnected().then(
                  () => rpc(request, latest, !1, !0),
                  () => {
                    throw surface(error, !1);
                  },
                );
              throw surface(error, current === generation);
            })
            .finally(() => {
              pendingRpc--;
              if (pendingRpc === 0 && pendingUpgradeUrl) maybeApplyPendingUpgrade();
            });
      }
      function rpcLatest(key, request) {
        if (!isRead(request))
          return Promise.reject(Error("Only reads can be coalesced"));
        const previous = latestReads.get(key);
        if (previous && !previous.submitted)
          return ((previous.request = request), previous.promise);
        const slot = { request, submitted: !1 };
        return (
          latestReads.set(key, slot),
          (slot.promise = rpc(request, slot).finally(() => {
            latestReads.get(key) === slot && latestReads.delete(key);
          })),
          slot.promise
        );
      }
      // 폴링은 직전 etag를 보내고, 바뀐 게 없으면 데몬이 본문을 생략한다(unchanged). 화면도 다시 그리지 않는다.
      // 변경 피드: 새 데몬은 capabilities.change_feed를 알리고, 그걸 본 클라이언트만 snapshot에 feed 간격(ms)을 싣는다.
      // 데몬은 같은 간격으로 같은 스냅샷을 계산해 바뀐 것만 같은 채널로 푸시한다. rev는 늦게 온 옛 스냅샷을 거른다.
      // A liveness probe waits longer than one cellular stall before it gives up on the socket.
      const FEED_FALLBACK = 5000,
        PROBE_DEADLINE = 8000,
        wanted = () =>
          globalThis.document?.hidden ? 0 : M.activeTerminal ? 10000 : 2500;
      const query = () => ({
        action: "snapshot",
        ...(last?.etag && { since: last.etag }),
        ...(last?.capabilities?.change_feed &&
          denied !== generation && { feed: wanted() }),
      });
      // 옛 데몬은 모르는 feed 필드를 확정 거절한다. 이 연결에서 피드가 아직 받아들여지지 않았을 때만 그렇게 보고
      // 읽기 요청을 feed 없이 한 번만 다시 묻는다. 이미 켜진 뒤의 오류는 그대로 올리고 피드·재동기화를 유지한다.
      const downgrade = (request, current, e, again) => {
        if (
          !("feed" in request) ||
          !e?.definitive ||
          current !== generation ||
          armed > 0
        )
          throw e;
        denied = current;
        return again();
      };
      function apply(data, push) {
        if (!push) armed = Number.isSafeInteger(data.feed) ? data.feed : 0;
        if (Number.isSafeInteger(data.rev)) {
          if (data.rev < rev) return last;
          rev = data.rev;
        }
        if ((data.unchanged || push) && last && data.etag === last.etag)
          return last;
        for (const s of data.sessions || [])
          if (!Number.isSafeInteger(s.id) || s.id <= 0)
            throw Error("Unsupported session ID. Update the desktop.");
        last = data;
        options.onSnapshot?.(data);
        return data;
      }
      const PUSH = C.enc.encode('{"push":'),
        pushed = (b) => {
          if (b?.[4] !== 0x65 || b[5] !== 6) return null;
          let at = 6;
          while (b[at] & 128) at++;
          at++;
          if (!PUSH.every((c, i) => b[at + i] === c)) return null;
          try {
            return JSON.parse(reader(b.slice(6)).text());
          } catch {
            return {};
          }
        };
      function feedPush(current, p) {
        if (current !== generation) return;
        if (p?.push === "chat_delta" || p?.push === "chat_stale") {
          try {
            options.onChatPush?.(p);
          } catch (e) {
            options.onError?.(e);
          }
          return;
        }
        try {
          if (p.data && typeof p.data === "object") apply(p.data, true);
          else refresh().catch(() => {});
        } catch (e) {
          options.onError?.(e);
        }
      }
      function snapshot(current, operation) {
        const pending = operation
          .then((data) =>
            current === generation ? apply(data, false) : undefined,
          )
          .finally(() => {
            refreshing === pending && (refreshing = null);
          });
        return ((refreshing = pending), pending);
      }
      function refresh(mode = !1) {
        if (refreshing) return refreshing;
        const request = query(),
          current = generation;
        return snapshot(
          current,
          rpc(request, undefined, mode).catch((e) =>
            downgrade(request, current, e, () => rpc(query(), undefined, mode)),
          ),
        );
      }
      // 숨기면 피드를 멈춘다(feed:0). 진행 중인 갱신이 옛 간격을 실었을 수 있어 그 뒤에 맞춘다.
      const UPGRADE_BASE_MS = 15000,
        UPGRADE_MAX_MS = 120000,
        UPGRADE_1013_COOLDOWN_MS = 60000,
        UPGRADE_IDLE_RECHECK_MS = 2000,
        upgradeActivityBusy = () =>
          (terminalSockets.size > 0 &&
            Boolean(globalThis.KrillMobile?.terminal?.updateBusy?.(""))) ||
          Boolean(globalThis.KrillMobile?.voice?.active) ||
          Boolean(globalThis.KrillMobile?.update?.held);
      function cancelTailscaleUpgrade() {
        clearTimeout(upgradeTimer);
        upgradeTimer = null;
        clearTimeout(upgradeRetryTimer);
        upgradeRetryTimer = null;
        upgradeGen++;
        pendingUpgradeUrl = null;
      }
      function tailscaleCandidate() {
        if (
          !connected ||
          stopped ||
          pair ||
          authBlocked ||
          manualRelayPin ||
          timing?.route !== "relay" ||
          !credentials?.device_id ||
          !credentials?.credential ||
          globalThis.document?.hidden
        )
          return null;
        const routes = options.endpoint?.availableRoutes?.() || [];
        const ts = routes.find((r) => r.kind === "tailscale");
        if (!ts || rejectedRoutes.has(ts.url) || isAuthInterrupted(ts.url)) return null;
        return ts;
      }
      function maybeApplyPendingUpgrade() {
        const url = pendingUpgradeUrl;
        if (
          !url ||
          !connected ||
          stopped ||
          connecting ||
          manualRelayPin ||
          timing?.route !== "relay" ||
          !tailscaleCandidate()
        )
          return false;
        if (pendingRpc > 0 || uncertainMutation) return false;
        if (upgradeActivityBusy()) {
          if (!upgradeRetryTimer) {
            upgradeRetryTimer = setTimeout(() => {
              upgradeRetryTimer = null;
              maybeApplyPendingUpgrade();
            }, UPGRADE_IDLE_RECHECK_MS);
          }
          return false;
        }
        clearTimeout(upgradeRetryTimer);
        upgradeRetryTimer = null;
        pendingUpgradeUrl = null;
        if (!options.endpoint?.selectRoute?.(url)) return false;
        explicitRouteUrl = url;
        upgradeCutoverPending = !0;
        reconnect(false);
        return true;
      }
      function scheduleTailscaleUpgrade(reset = !1) {
        clearTimeout(upgradeTimer);
        upgradeTimer = null;
        if (reset) upgradeDelay = UPGRADE_BASE_MS;
        const ts = tailscaleCandidate();
        if (!ts) return;
        const current = generation,
          probeGen = ++upgradeGen,
          wait = Math.max(upgradeDelay, upgradeCooldownUntil - Date.now());
        upgradeTimer = setTimeout(async () => {
          upgradeTimer = null;
          if (probeGen !== upgradeGen || current !== generation) return;
          const target = tailscaleCandidate();
          if (!target) return;
          try {
            const probeStarted = clock(),
              reply = await authenticateRoute(target.url, credentials);
            if (probeGen !== upgradeGen || current !== generation || !connected || stopped)
              return;
            lastUpgradeProbeMs = Number.isFinite(reply?.probeMs)
              ? reply.probeMs
              : Math.max(0, Math.round(clock() - probeStarted));
            if (
              (reply?.device_id &&
                credentials?.device_id &&
                reply.device_id !== credentials.device_id) ||
              (reply?.desktop?.host_id &&
                credentials?.host_id &&
                reply.desktop.host_id !== credentials.host_id)
            ) {
              rejectedRoutes.add(target.url);
              return;
            }
            if (!tailscaleCandidate()) return;
            pendingUpgradeUrl = target.url;
            if (!maybeApplyPendingUpgrade() && connected && current === generation) {
              // Deferred until in-flight RPCs / uncertain mutation / active terminal or voice clear.
            }
          } catch (error) {
            if (probeGen !== upgradeGen || current !== generation || !connected || stopped)
              return;
            if (error?.authenticationRejected) {
              rejectedRoutes.add(target.url);
              return;
            }
            if (error?.message?.includes("temporarily limited")) {
              upgradeCooldownUntil = Date.now() + UPGRADE_1013_COOLDOWN_MS;
            }
            upgradeDelay = Math.min(upgradeDelay * 2, UPGRADE_MAX_MS);
            scheduleTailscaleUpgrade(!1);
          }
        }, wait);
      }
      function visibility() {
        if (!globalThis.document?.hidden) {
          visibleAt = Date.now();
          if (connected && timing?.route === "relay") scheduleTailscaleUpgrade(!0);
        } else {
          cancelTailscaleUpgrade();
        }
        const current = generation;
        if (connected && armed > 0 && globalThis.document?.hidden)
          Promise.resolve(refreshing)
            .catch(() => {})
            .then(() => {
              if (
                connected &&
                current === generation &&
                armed > 0 &&
                armed !== wanted()
              )
                return refresh("silent");
            })
            .catch(() => {});
      }
      globalThis.document?.addEventListener?.("visibilitychange", visibility);
      // 다른 요청이 진행 중이면 그 요청의 마감이 이미 연결을 확인한다.
      function probe(force = !1) {
        const current = generation;
        if (connected && (force || armed > 0) && !globalThis.document?.hidden && !pendingRpc)
          return refresh(!0).catch((e) => {
            connected && current === generation && options.onError?.(e);
          });
      }
      const conn = globalThis.navigator?.connection;
      let lastConnType = typeof conn?.type === "string" ? conn.type : null,
        lastNqeReconnect = 0;
      function onConnectionChange() {
        if (stopped) return;
        const nextType = typeof conn?.type === "string" ? conn.type : null;
        const switched =
          lastConnType !== null && nextType !== null && nextType !== lastConnType;
        lastConnType = nextType;
        if (globalThis.document?.hidden) return;
        if (!switched) {
          if (!connected && !connecting) {
            const now = Date.now();
            if (now - lastNqeReconnect >= 3000) {
              lastNqeReconnect = now;
              resume(!1);
            }
          } else if (connected && pendingRpc === 0 && armed > 0) probe(!0);
          return;
        }
        if (connected && pendingRpc > 0) {
          resume(!0);
          return;
        }
        resume("network");
      }
      conn?.addEventListener?.("change", onConnectionChange);
      // 숨은 탭은 갱신하지 않고(복귀 시 resume이 즉시 갱신), 라이브 터미널이 열려 있으면 화면 스트림이 주가 되므로 간격을 늘린다.
      // 피드가 켜져 있으면 타이머는 로컬 확인만 한다: 간격이 바뀌었으면(터미널 전환) 묻고,
      // 5초 동안 아무 프레임도 없으면 작은 snapshot(since)으로 살아 있는지 묻는다. 5초 안에 답이 없으면 끊고 다시 붙는다.
      function poll() {
        if ((clearTimeout(timer), !connected || stopped)) return;
        const current = generation;
        timer = setTimeout(
          async () => {
            if (
              !globalThis.document?.hidden &&
              (!armed || armed !== wanted())
            )
              try {
                await refresh();
              } catch (e) {
                connected && current === generation && options.onError?.(e);
              }
            else if (Date.now() - heard >= FEED_FALLBACK) await probe();
            poll();
          },
          armed > 0 ? 2500 : M.activeTerminal ? 10000 : 2500,
        );
      }
      async function connect() {
        if (authBlocked && !connecting && !stopped && !connected) {
          status(
            "disconnected",
            "Desktop rejected authentication. Access may have been revoked; scan a fresh QR code.",
          );
          return;
        }
        if (
          connecting ||
          stopped ||
          connected ||
          authBlocked ||
          options.endpoint?.updatePending
        )
          return;
        if (Date.now() < retryNotBefore) {
          retry();
          return;
        }
        ((connecting = !0),
          clearTimeout(retryTimer),
          (retryTimer = null),
          clearTimeout(resumeTimer),
          (resumeTimer = null),
          (nextRetryAt = 0),
          clearTimeout(timer));
        const preferredSwitchUrl = explicitRouteUrl;
        explicitRouteUrl = null;
        diagnosticsTrace = M.diagnostics?.attempt(retryCount, diagnosticsTrace);
        const trace = diagnosticsTrace;
        const current = ++generation,
          controller = (connectController = new AbortController()),
          isCurrent = () =>
            !stopped && current === generation && !controller.signal.aborted;
        queue = [];
        waiters = [];
        failed = null;
        channel = null;
        routeAlternative = false;
        armed = 0;
        rev = 0;
        timing = { started: clock() };
        status("connecting", "Connecting…");
        await serial;
        mutationBarrier = Promise.resolve();
        if (!isCurrent()) return;
        mark("queueMs");
        let stage = 0,
          established = false,
          attempted,
          quick = !1,
          cleanupRace = null,
          allRoutesTried = !1;
        try {
          if (!pair && !credentials)
            throw Error(
              "Scan a fresh QR code from desktop Settings \u2192 Mobile.",
            );
          const ensureCurrent = () => {
              if (stopped || current !== generation || failed)
                throw (
                  failed ||
                  transportClosed(
                    "Disconnected. Pending actions were not resent.",
                  )
                );
            },
            noop = () => {},
            classifyRoute = (url) => {
              const target = new URL(url),
                octets = target.hostname.split(".").map(Number);
              return target.pathname.startsWith("/r/")
                ? "relay"
                : (octets.length === 4 &&
                      octets[0] === 100 &&
                      octets[1] >= 64 &&
                      octets[1] <= 127) ||
                    target.hostname.endsWith(".ts.net")
                  ? "tailscale"
                  : "direct";
            };
          try {
            await connectDeadline(current, async (advanceStage) => {
              // 인증 뒤 프레임은 도착 순서대로 바로 연다. 피드 푸시는 응답 대기열을 거치지 않는다.
              const onMessage = (e) => {
                  if (current !== generation) return;
                  heard = Date.now();
                  received++;
                  let data = e.data;
                  if (typeof data === "string") {
                    if (channel || stage >= 2) {
                      disconnect(
                        Object.assign(Error("Unexpected daemon response"), {
                          diagnosticReason: "protocol_error",
                        }),
                      );
                      return;
                    }
                  } else if (stage >= 2 && !channel) {
                    disconnect(
                      Object.assign(Error("Unexpected pre-auth frame"), {
                        diagnosticReason: "protocol_error",
                      }),
                    );
                    return;
                  }
                  if (channel && typeof data !== "string") {
                    try {
                      data = channel.open(data);
                    } catch (error) {
                      error.diagnosticReason ||= "protocol_error";
                      disconnect(error);
                      return;
                    }
                    const p = pushed(data);
                    if (p) {
                      feedPush(current, p);
                      return;
                    }
                  }
                  const w = waiters.shift();
                  if (w) w.resolve(data);
                  else queue.push(data);
                };
              let reportedError = false;
              const end = (e) => {
                  const diagnosticReason =
                      e?.code === 1008 || e?.code === 4009
                        ? "auth_rejected"
                        : globalThis.navigator?.onLine === false
                          ? "network_offline"
                          : e?.code
                            ? "websocket_closed"
                            : "websocket_error",
                    reportEnd = () =>
                      trace?.report(
                        diagnosticReason === "auth_rejected"
                          ? "mobile_auth_failed"
                          : "mobile_connect_failed",
                        {
                          reason: diagnosticReason,
                          ws_code: e?.code,
                          route: timing.route,
                          phase: !established
                            ? [
                                "socket_open",
                                "challenge",
                                "authentication",
                                "ipc",
                                "snapshot",
                              ][stage]
                            : "ipc",
                        },
                      );
                  if (current !== generation) {
                    if (!stopped && reportedError && e?.code && e.code !== 1000) {
                      reportedError = false;
                      reportEnd();
                    }
                    return;
                  }
                  if (
                    !failed ||
                    (e?.code && failed.diagnosticReported) ||
                    diagnosticReason === "auth_rejected"
                  ) {
                    reportedError = !e?.code;
                    reportEnd();
                  }
                  const capacity = e?.code === 4009,
                    cooldown = e?.code === 1013,
                    denied = e?.code === 1008 || capacity;
                  if (denied && !pair && !capacity) {
                    rejectedRoutes.add(attempted);
                    routeAlternative =
                      !allRoutesTried &&
                      !!options.endpoint?.fallback?.(attempted) &&
                      !rejectedRoutes.has(socketUrl());
                  }
                  if (denied && !routeAlternative) {
                    authBlocked = true;
                    clearTimeout(retryTimer);
                    failReconnectWaiters();
                    if (!pair && !capacity)
                      options.endpoint?.setAuthBlocked?.(true);
                  }
                  if (cooldown) retryNotBefore = Date.now() + 65000;
                  const tailscaleUnreachable =
                    !denied && !cooldown && !capacity && timing.route === "tailscale" && stage === 0;
                  const hostRestartClose =
                    !denied && !cooldown && !capacity && e?.code === 1012;
                  const hasPendingActions = pendingRpc > 0;
                  const error = Error(
                    capacity
                      ? "Desktop device limit reached. Revoke an unused device in desktop Settings → Mobile, then scan a new QR code."
                      : cooldown
                        ? "Connection temporarily limited. Wait before reconnecting."
                        : denied
                          ? pair
                            ? "This QR code expired or was already used. Tap New QR code on desktop and scan again."
                            : "Desktop rejected authentication. Access may have been revoked; scan a fresh QR code."
                          : tailscaleUnreachable
                            ? "Could not connect to desktop over Tailscale. Check that Tailscale is connected on both devices."
                            : hasPendingActions
                              ? "Disconnected. Pending actions were not resent."
                              : "Disconnected. Reconnecting…",
                  );
                  error.diagnosticReason = diagnosticReason;
                  error.diagnosticReported = true;
                  error.transport = !denied;
                  if (hostRestartClose) error.retryDelayMs = 350;
                  if (denied && failed) {
                    failed = error;
                    status("disconnected", error.message);
                    return;
                  }
                  disconnect(error);
                },
                rawUrls = options.endpoint?.socketUrls?.() || [socketUrl()],
                urls =
                  pair || !credentials || rawUrls.length < 2
                    ? [rawUrls[0]]
                    : (() => {
                        // Only a 1008 rejection removes a route. One interrupted while authenticating
                        // goes last instead, so a dead other route cannot strand the phone until reload.
                        const usable = rawUrls.filter((u) => !rejectedRoutes.has(u)),
                          list = usable.length ? usable : rawUrls,
                          late = (u) => isAuthInterrupted(u);
                        return [...list.filter((u) => !late(u)), ...list.filter(late)];
                      })();
              let active, challenge;
              if (urls.length === 1) {
                attempted = urls[0];
                timing.route = classifyRoute(attempted);
                trace?.mark("socket_open", { route: timing.route });
                active = socket = new WebSocket(attempted);
                active.binaryType = "arraybuffer";
                active.addEventListener("message", onMessage);
                active.addEventListener("close", end);
                active.addEventListener("error", end);
                await new Promise((resolve, reject) => {
                  active.addEventListener(
                    "open",
                    () => {
                      if (timing.route !== "relay") stage = 1;
                      resolve();
                    },
                    { once: true },
                  );
                  active.addEventListener(
                    "error",
                    () => reject(Error("Could not connect to desktop")),
                    { once: true },
                  );
                  active.addEventListener(
                    "close",
                    () => reject(failed || Error("Disconnected")),
                    { once: true },
                  );
                });
                ensureCurrent();
                mark("socketOpenMs");
                if (timing.route !== "relay") {
                  advanceStage();
                  trace?.mark("challenge");
                }
                const challengeBytes = await next();
                ensureCurrent();
                if (stage < 1) {
                  stage = 1;
                  trace?.mark("challenge");
                }
                challenge = JSON.parse(challengeBytes);
                stage = 2;
                advanceStage();
                mark("challengeMs");
                if (challenge.version !== 2)
                  throw Error("Unsupported desktop protocol");
              } else {
                challenge = await new Promise((resolve, reject) => {
                  const legs = [];
                  let nextIndex = 0,
                    staggerTimer = null,
                    settled = false;
                  const detachAll = (except = null) => {
                    clearTimeout(staggerTimer);
                    staggerTimer = null;
                    controller.signal.removeEventListener("abort", onAbort);
                    for (const leg of legs) {
                      leg.detach();
                      if (leg !== except && leg.socket && !leg.failed) {
                        leg.socket.addEventListener("error", noop);
                        try {
                          leg.socket.close();
                        } catch {}
                      }
                    }
                  };
                  cleanupRace = () => {
                    if (settled) return;
                    settled = true;
                    cleanupRace = null;
                    allRoutesTried = legs.length === urls.length;
                    detachAll();
                  };
                  function onAbort() {
                    if (settled) return;
                    cleanupRace?.();
                    reject(
                      failed ||
                        transportClosed(
                          "Disconnected. Pending actions were not resent.",
                        ),
                    );
                  }
                  if (controller.signal.aborted) {
                    onAbort();
                    return;
                  }
                  controller.signal.addEventListener("abort", onAbort, {
                    once: true,
                  });
                  const priority = (leg) => {
                      const code = leg.closeEvent?.code;
                      return code === 4009
                        ? 5
                        : code === 1013
                          ? 4
                          : code === 1008
                            ? 3
                            : code
                              ? 2
                              : leg.protocolError
                                ? 0
                                : 1;
                    },
                    finishAllFailed = () => {
                      if (settled) return;
                      settled = true;
                      cleanupRace = null;
                      allRoutesTried = legs.length === urls.length;
                      detachAll();
                      let chosen = legs[0];
                      for (const leg of legs)
                        if (priority(leg) > priority(chosen)) chosen = leg;
                      attempted = chosen.url;
                      timing.route = chosen.route;
                      socket = chosen.socket;
                      if (chosen.protocolError && priority(chosen) === 0) {
                        stage = 1;
                        trace?.mark("challenge", { route: chosen.route });
                        reject(chosen.protocolError);
                        return;
                      }
                      stage =
                        chosen.route !== "relay" &&
                        chosen.socketOpenMs !== undefined
                          ? 1
                          : 0;
                      trace?.mark(stage === 1 ? "challenge" : "socket_open", {
                        route: chosen.route,
                      });
                      if (!chosen.closeEvent && chosen.socket)
                        chosen.socket.addEventListener(
                          "close",
                          (e) => {
                            attempted = chosen.url;
                            timing.route = chosen.route;
                            end(e);
                          },
                          { once: true },
                        );
                      end(chosen.closeEvent || {});
                      reject(
                        failed ||
                          chosen.error ||
                          Error("Could not connect to desktop"),
                      );
                    },
                    failLeg = (leg, event, isClose, err) => {
                      if (settled) return;
                      if (isClose && event?.code) {
                        leg.closeEvent = event;
                        if (event.code === 1008 && !pair)
                          rejectedRoutes.add(leg.url);
                      }
                      if (leg.failed) {
                        if (
                          nextIndex >= urls.length &&
                          legs.length === urls.length &&
                          legs.every((l) => l.failed)
                        )
                          finishAllFailed();
                        return;
                      }
                      leg.failed = true;
                      leg.error =
                        err ||
                        (isClose
                          ? Error("Disconnected")
                          : Error("Could not connect to desktop"));
                      if (nextIndex < urls.length) {
                        clearTimeout(staggerTimer);
                        staggerTimer = null;
                        startLeg(nextIndex);
                        return;
                      }
                      if (
                        legs.length === urls.length &&
                        legs.every((l) => l.failed)
                      )
                        finishAllFailed();
                    };
                  function startLeg(index) {
                    if (settled || index < nextIndex || index >= urls.length)
                      return;
                    nextIndex = index + 1;
                    const url = urls[index],
                      route = classifyRoute(url),
                      leg = {
                        url,
                        route,
                        socket: null,
                        socketOpenMs: undefined,
                        failed: false,
                        closeEvent: null,
                        protocolError: null,
                        error: null,
                        detach: noop,
                      };
                    legs.push(leg);
                    if (
                      index === 0 ||
                      legs.slice(0, index).every((l) => l.failed)
                    ) {
                      attempted = url;
                      timing.route = route;
                      if (stage < 1) trace?.mark("socket_open", { route });
                    }
                    if (nextIndex < urls.length) {
                      clearTimeout(staggerTimer);
                      // Explicit route switches (e.g. Relay -> Tailscale) and previously interrupted
                      // routes get a head start (scaled by 2x probe RTT up to 8s for upgrade cutovers)
                      // so a fast Relay challenge does not hijack a slower DERP Tailscale leg.
                      const isPreferredSwitch =
                          preferredSwitchUrl &&
                          url === preferredSwitchUrl &&
                          urls[nextIndex] !== preferredSwitchUrl,
                        headStartMs =
                          isPreferredSwitch && upgradeCutoverPending
                            ? Math.min(
                                8000,
                                Math.max(2000, lastUpgradeProbeMs * 2),
                              )
                            : 2000;
                      staggerTimer = setTimeout(
                        () => {
                          staggerTimer = null;
                          startLeg(nextIndex);
                        },
                        isPreferredSwitch ||
                          (isAuthInterrupted(urls[nextIndex]) &&
                            !isAuthInterrupted(url))
                          ? headStartMs
                          : 250,
                      );
                    }
                    let ws;
                    try {
                      ws = new WebSocket(url);
                    } catch (err) {
                      failLeg(leg, null, false, err);
                      return;
                    }
                    ws.binaryType = "arraybuffer";
                    leg.socket = ws;
                    if (
                      index === 0 ||
                      legs.slice(0, index).every((l) => l.failed)
                    )
                      socket = ws;
                    const onOpen = () => {
                        if (settled || leg.failed) return;
                        leg.socketOpenMs = Math.max(
                          0,
                          clock() - timing.started,
                        );
                        if (leg.route !== "relay" && stage < 1) {
                          stage = 1;
                          advanceStage();
                          timing.socketOpenMs = leg.socketOpenMs;
                          trace?.mark("challenge");
                        }
                      },
                      onLegMessage = (e) => {
                        if (settled || leg.failed) return;
                        let parsed;
                        try {
                          const raw =
                            typeof e.data === "string"
                              ? e.data
                              : decode.decode(e.data);
                          parsed = JSON.parse(raw);
                          if (parsed?.version !== 2)
                            throw Error("Unsupported desktop protocol");
                        } catch (err) {
                          leg.protocolError = err;
                          leg.detach();
                          ws.addEventListener("error", noop);
                          try {
                            ws.close();
                          } catch {}
                          failLeg(leg, null, false, err);
                          return;
                        }
                        settled = true;
                        cleanupRace = null;
                        leg.detach();
                        options.endpoint?.selectRoute?.(leg.url);
                        attempted = leg.url;
                        active = socket = ws;
                        timing.route = leg.route;
                        timing.socketOpenMs =
                          leg.socketOpenMs ??
                          Math.max(0, clock() - timing.started);
                        heard = Date.now();
                        if (stage < 1) trace?.mark("challenge", { route: leg.route });
                        stage = 2;
                        ws.addEventListener("message", onMessage);
                        ws.addEventListener("close", end);
                        ws.addEventListener("error", end);
                        detachAll(leg);
                        advanceStage();
                        mark("challengeMs");
                        resolve(parsed);
                      },
                      onLegError = (e) => failLeg(leg, e, false),
                      onLegClose = (e) => failLeg(leg, e, true);
                    leg.detach = () => {
                      ws.removeEventListener?.("open", onOpen);
                      ws.removeEventListener?.("message", onLegMessage);
                      ws.removeEventListener?.("error", onLegError);
                      ws.removeEventListener?.("close", onLegClose);
                      leg.detach = noop;
                    };
                    ws.addEventListener("open", onOpen);
                    ws.addEventListener("message", onLegMessage);
                    ws.addEventListener("error", onLegError);
                    ws.addEventListener("close", onLegClose);
                  }
                  startLeg(0);
                });
                ensureCurrent();
              }
              const nonce = crypto.getRandomValues(new Uint8Array(32));
              trace?.mark("authentication");
              const pairing = !!pair,
                secret = pairing
                  ? C.unbase64(pair.secret)
                  : C.sha256(C.unhex(credentials.credential));
              channel = new C.Channel(
                secret,
                C.concat(C.unhex(challenge.challenge), nonce),
              );
              secret.fill(0);
              active.send(
                JSON.stringify({
                  token: pairing ? pair.ticket : null,
                  device_id: pairing ? null : credentials.device_id,
                  client_nonce: C.hex(nonce),
                }),
              );
              send(
                C.enc.encode(
                  JSON.stringify({ label: options.label || "Mobile browser" }),
                ),
              );
              // 게이트웨이는 proof 프레임만 읽고 나머지를 IPC로 넘기며 협상은 교집합이다. ServerHello를 기다리지 않고
              // ClientHello(전 비트 제시 = 서버 제시값 그대로)와 첫 snapshot 요청을 바로 보내 왕복을 줄인다.
              send(
                frame(
                  2,
                  C.concat(
                    v(1),
                    v(1),
                    v(FEATURES),
                    v(0),
                    text("krill-mobile-pwa"),
                  ),
                ),
              );
              const firstRequest = query();
              ask(firstRequest);
              mark("proofSentMs");
              const authBytes = await plain();
              ensureCurrent();
              const auth = JSON.parse(decode.decode(authBytes));
              stage = 3;
              advanceStage();
              mark("authenticatedMs");
              if (auth.credential || options.endpoint) {
                credentials = options.endpoint
                  ? options.endpoint.authenticated(auth)
                  : auth;
                pair = null;
                options.onAuthenticated?.(credentials);
              }
              trace?.mark("ipc");
              const hello = await plain();
              ensureCurrent();
              if (hello[4] !== 1) throw Error("Unexpected daemon response");
              advanceStage();
              mark("helloMs");
              connected = true;
              warmTerminal();
              stage = 4;
              trace?.mark("snapshot");
              const first = serial.then(() =>
                answer(current).catch((e) =>
                  downgrade(firstRequest, current, e, () => {
                    ask(query());
                    return answer(current);
                  }),
                ),
              );
              serial = first.catch(() => {});
              mutationBarrier = serial;
              const pending = snapshot(current, first),
                resumed = !!last;
              if (resumed) {
                mark("readyMs");
                status("ready", "Encrypted · connected");
              }
              await pending;
              ensureCurrent();
              if (!resumed) mark("readyMs");
              retryDelay = 1000;
              rejectedRoutes.clear();
              // Only the route that just authenticated is cleared: another that failed mid-handshake stays
              // last, so it cannot win the next race on a fast challenge and fail again.
              authInterruptedRoutes.delete(attempted);
              retryCount = 0;
              trace?.ok();
              nextRetryAt = 0;
              retryNotBefore = 0;
              warmTerminal();
              if (!resumed) status("ready", "Encrypted · connected");
              established = true;
              for (const fn of routeListeners) fn();
              poll();
              if (timing?.route === "relay") {
                if (upgradeCutoverPending) {
                  upgradeCutoverPending = !1;
                  upgradeDelay = Math.min(upgradeDelay * 2, UPGRADE_MAX_MS);
                  scheduleTailscaleUpgrade(!1);
                } else {
                  scheduleTailscaleUpgrade(!0);
                }
              } else {
                upgradeCutoverPending = !1;
                upgradeDelay = UPGRADE_BASE_MS;
                cancelTailscaleUpgrade();
              }
            });
          } finally {
            cleanupRace?.();
          }
          if (!isCurrent()) return;
        } catch (e) {
          if (!isCurrent()) return;
          const reason =
              e.diagnosticReason ||
              failed?.diagnosticReason ||
              (navigator.onLine === false
                ? "network_offline"
                : "protocol_error"),
            transientConnect =
              reason === "timeout" || reason === "network_offline";
          if (!e.diagnosticReported && !failed?.diagnosticReported)
            trace?.report(
              authBlocked ||
                reason === "auth_rejected"
                ? "mobile_auth_failed"
                : "mobile_connect_failed",
              {
                reason,
                ...M.diagnostics?.exception(e),
              },
            );
          if ((mark("failedMs"), retryCount++, stage < 2 && !authBlocked)) {
            const located = await options.endpoint?.locate({
              isCurrent,
              signal: controller.signal,
              diagnosticsTrace: trace,
            });
            if (!isCurrent()) return;
            if (located) stopped = !0;
            else
              try {
                (socketUrl() === attempted &&
                  options.endpoint?.fallback?.(attempted),
                  (quick =
                    !allRoutesTried &&
                    retryDelay <= 1e3 &&
                    socketUrl() !== attempted));
              } catch {}
          } else if (transientConnect && (stage === 2 || stage === 3) && !authBlocked) {
            try {
              (socketUrl() === attempted &&
                options.endpoint?.fallback?.(attempted),
                (quick = retryDelay <= 1e3 && socketUrl() !== attempted));
            } catch {}
          }
          if (
            !transientConnect &&
            (stage === 2 || stage === 3) &&
            !pair &&
            !authBlocked &&
            (e?.transport || failed?.transport)
          ) {
            authInterruptedRoutes.set(attempted, Date.now());
            if (options.endpoint?.fallback?.(attempted) && socketUrl() !== attempted && !isAuthInterrupted(socketUrl())) {
              routeAlternative = true;
              quick = true;
            }
          }
          // A transport or protocol failure while authenticating is not an explicit rejection: the daemon
          // signals rejections with 1008/4009, and its failure budget answers bad proofs with 1013.
          // Timeouts, interruptions, and stale/malformed frames never trip permanent auth lockout.
          (options.onError?.(e),
            disconnect(e),
            status("disconnected", failed?.message || e.message));
        } finally {
          (connectController === controller && (connectController = null),
            controller.abort(),
            current === generation &&
              ((connecting = !1), connected || retry(quick ? 0 : retryDelay)));
        }
      }
      function reconnect(acknowledge = !0) {
        if (acknowledge) {
          manualRelayPin = !1;
          upgradeCutoverPending = !1;
          upgradeDelay = UPGRADE_BASE_MS;
        }
        cancelTailscaleUpgrade();
        if (authBlocked) {
          last = null;
          options.endpoint?.setAuthBlocked?.(false);
        }
        rejectedRoutes.clear();
        (acknowledge && (uncertainMutation = !1),
          connectController?.abort(),
          disconnect(
            transportClosed(
              pendingRpc > 0
                ? "Reconnecting\u2026 Pending actions were not resent."
                : "Reconnecting\u2026",
            ),
            false,
          ),
          generation++,
          (connecting = !1),
          (refreshing = null),
          (authBlocked = !1),
          options.endpoint?.clearUpdatePending?.(),
          (retryDelay = 1e3),
          connect());
      }
      function switchRoute(kind) {
        const routes = options.endpoint?.availableRoutes?.() || [];
        const target = routes.find((r) => r.kind === kind);
        if (!target || !options.endpoint?.selectRoute?.(target.url)) return false;
        manualRelayPin = kind === "relay";
        upgradeCutoverPending = !1;
        cancelTailscaleUpgrade();
        retryNotBefore = nextRetryAt = 0;
        rejectedRoutes.clear();
        authInterruptedRoutes.clear();
        explicitRouteUrl = target.url;
        reconnect(false);
        return true;
      }
      function resume(stale) {
        if (stale === "network") {
          authInterruptedRoutes.clear();
          upgradeCutoverPending = !1;
        }
        if (!connected) {
          if (stale === "backoff") {
            if (!connecting && !retryTimer) retry();
            return;
          }
          // An attempt started before the background may be stuck on a dead path; the 1013 wait still holds.
          if (stale && connecting && !authBlocked) {
            reconnect(!1);
            return;
          }
          ((retryDelay = 1e3), connect());
          return;
        }
        // A changed network leaves the socket on the old path, so it is replaced at once. After a long
        // background an open socket is asked once with the probe deadline instead of being dropped.
        if (stale === "network" || !socket || socket.readyState > 1) {
          reconnect(!1);
          return;
        }
        // The idle spare socket is the first to lose its NAT mapping, so a long background replaces it.
        (stale ||
          !warm ||
          warm.socket.readyState === 2 ||
          warm.socket.readyState === 3 ||
          warm.socket.closed) &&
          (clearWarm(!0), warmTerminal());
        const current = generation;
        if (stale) {
          // The probe may queue behind an earlier request, so liveness is judged by any inbound frame.
          const since = received;
          clearTimeout(resumeTimer);
          resumeTimer = setTimeout(() => {
            resumeTimer = null;
            if (
              connected &&
              current === generation &&
              received === since &&
              !globalThis.document?.hidden
            ) {
              const error = transportClosed("Disconnected. Reconnecting\u2026");
              error.diagnosticReason = "timeout";
              disconnect(error);
            }
          }, PROBE_DEADLINE);
        }
        refresh(!!stale).catch((e) => {
          connected && current === generation && options.onError?.(e);
        });
      }
      return {
        connect,
        rpc,
        rpcLatest,
        refresh,
        reconnect,
        switchRoute,
        availableRoutes() {
          return options.endpoint?.availableRoutes?.() || [];
        },
        recoverRoute(url) {
          if (stopped || connected) return false;
          if (!options.endpoint?.selectRoute?.(url))
            throw Error("Desktop address is unavailable.");
          retryNotBefore = nextRetryAt = 0;
          upgradeCutoverPending = !1;
          rejectedRoutes.clear();
          authInterruptedRoutes.clear();
          explicitRouteUrl = url;
          reconnect(false);
          return true;
        },
        get updateBusy() {
          return connecting || !!pair || pendingRpc > 0 || uncertainMutation;
        },
        get state() {
          return {
            ...state,
            retryAt: Math.max(retryNotBefore, nextRetryAt),
            retryCount,
            blocked: authBlocked,
            route: timing?.route || null,
            timings: timings(),
          };
        },
        setPair(nextPair) {
          ((pair = nextPair), (credentials = null), (last = null), reconnect());
        },
        get ready() {
          return connected;
        },
        get blocked() {
          return authBlocked;
        },
        get credentials() {
          return credentials;
        },
        setActive(active) {
          ((terminalActive = !!active),
            terminalActive ? warmTerminal() : clearWarm(!0));
        },
        prewarmTerminal() {
          warmTerminal(!0);
        },
        resume,
        onRouteChange(fn) {
          routeListeners.add(fn);
          return () => routeListeners.delete(fn);
        },
        terminalConnect() {
          if (!connected || !credentials)
            throw Error(
              connecting ? "Connecting\u2026" : "Reconnect to desktop first",
            );
          let out;
          if (
            warm &&
            warm.socket.readyState !== 2 &&
            warm.socket.readyState !== 3 &&
            !warm.socket.closed &&
            Date.now() - (warm.lastActivity || 0) < WARM_MAX_AGE
          ) {
            const w = warm;
            ((warm = null),
              w.cleanup(),
              (out = {
                socket: w.socket,
                credentials: w.credentials,
                channel: w.channel,
                messages: w.messages,
              }));
          } else
            (clearWarm(!0),
              (out = { socket: new WebSocket(socketUrl()), credentials }));
          terminalSockets.add(out.socket);
          out.socket.addEventListener("close", () => terminalSockets.delete(out.socket), { once: true });
          return (warmTerminal(), out);
        },
        close() {
          stopped = true;
          globalThis.document?.removeEventListener?.(
            "visibilitychange",
            visibility,
          );
          conn?.removeEventListener?.("change", onConnectionChange);
          connectController?.abort();
          clearTimeout(timer);
          clearTimeout(retryTimer);
          clearTimeout(resumeTimer);
          upgradeCutoverPending = false;
          cancelTailscaleUpgrade();
          clearWarm(true);
          failReconnectWaiters();
          disconnect(transportClosed("Disconnected"));
          generation++;
          connecting = false;
        },
      };
    },
  };
})();
