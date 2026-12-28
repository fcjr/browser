// Firefox's half of site data sharing. Rune's broker owns the policy. This
// file reports cookie changes, holds each new site until its storage has been
// copied from Chromium, and relays changes while a page on that site is open.
function startSiteData(emit) {
  const {
    clearTimeout,
    setInterval,
    setTimeout: later,
  } = ChromeUtils.importESModule("resource://gre/modules/Timer.sys.mjs");
  const chrome = () => Services.wm.getMostRecentWindow("navigator:browser");
  const delay = (ms) => new Promise((resolve) => later(resolve, ms));
  const send = (message) => emit({ SiteData: message });
  const report = (error) => Cu.reportError(error);

  // Cookies ----------------------------------------------------------------

  const SAME_SITE = [
    [-1, Ci.nsICookie.SAMESITE_UNSET],
    [0, Ci.nsICookie.SAMESITE_NONE],
    [1, Ci.nsICookie.SAMESITE_LAX],
    [2, Ci.nsICookie.SAMESITE_STRICT],
  ];
  // Firefox keeps every third-party cookie in a partition. Only those that
  // asked for one with Partitioned have an equivalent in Chromium.
  function describe(cookie) {
    const { userContextId, privateBrowsingId, partitionKey, firstPartyDomain } =
      cookie.originAttributes;
    if (userContextId || privateBrowsingId || firstPartyDomain) return null;
    const result = {
      name: cookie.name,
      value: cookie.value,
      domain: cookie.host,
      path: cookie.path,
      secure: cookie.isSecure,
      http_only: cookie.isHttpOnly,
      same_site: SAME_SITE.find(([, v]) => v === cookie.sameSite)?.[0] ?? -1,
      scheme:
        cookie.schemeMap & Ci.nsICookie.SCHEME_HTTPS
          ? 2
          : cookie.schemeMap & Ci.nsICookie.SCHEME_HTTP
            ? 1
            : 0,
    };
    if (!cookie.isSession) result.expires = cookie.expiry;
    if (partitionKey) {
      if (!cookie.isPartitioned || !partitionKey.startsWith("(")) return null;
      const [scheme, host, ...rest] = partitionKey.slice(1, -1).split(",");
      const port = rest.find((part) => part !== "f");
      const own = cookie.host.replace(/^\./, "");
      result.partition = {
        site: `${scheme}://${host}` + (port ? ":" + port : ""),
        foreign:
          rest.includes("f") || !(own === host || own.endsWith("." + host)),
      };
    }
    return result;
  }
  function attributes(cookie) {
    if (!cookie.partition) return {};
    const { site, foreign } = cookie.partition;
    const url = "https://" + cookie.domain.replace(/^\./, "") + "/";
    return {
      partitionKey: ChromeUtils.getPartitionKeyFromURL(site, url, foreign),
    };
  }
  let applying = false;
  function applyCookie({ sequence, set, delete: removed }) {
    let ok = false;
    // Observers run inside these calls, so this skips exactly our own changes.
    applying = true;
    try {
      if (set) {
        const session = set.expires === undefined;
        const result = Services.cookies.add(
          set.domain,
          set.path,
          set.name,
          set.value,
          set.secure,
          set.http_only,
          session,
          session
            ? Number.MAX_SAFE_INTEGER
            : Services.cookies.maybeCapExpiry(set.expires),
          attributes(set),
          SAME_SITE.find(([k]) => k === set.same_site)?.[1] ??
            Ci.nsICookie.SAMESITE_UNSET,
          set.secure || set.scheme === 2
            ? Ci.nsICookie.SCHEME_HTTPS
            : Ci.nsICookie.SCHEME_HTTP,
          !!set.partition,
        );
        ok = result.result === Ci.nsICookieValidation.eOK;
      } else {
        Services.cookies.remove(
          removed.domain,
          removed.name,
          removed.path,
          attributes(removed),
        );
        ok = true;
      }
    } catch (error) {
      report(error);
    } finally {
      applying = false;
    }
    send({ ack: sequence, ok });
  }
  Services.obs.addObserver((subject) => {
    if (applying) return;
    const change = subject.QueryInterface(Ci.nsICookieNotification);
    const N = Ci.nsICookieNotification;
    const cookie = change.cookie?.QueryInterface(Ci.nsICookie);
    const removed = change.action === N.COOKIE_DELETED;
    // Each engine expires and evicts its own copy. Batches are evictions.
    if (
      !cookie ||
      (removed && !cookie.isSession && cookie.expiry <= Date.now()) ||
      ![N.COOKIE_ADDED, N.COOKIE_CHANGED, N.COOKIE_DELETED].includes(
        change.action,
      )
    )
      return;
    const value = describe(cookie);
    if (value) send(removed ? { delete: value } : { set: value });
  }, "cookie-changed");

  // Storage ----------------------------------------------------------------

  // Firefox refuses parent-process localStorage requests that have no page
  // behind them. Lift that check only for the synchronous calls made here.
  const CHECK = "dom.storage.client_validation";
  const profile = Services.dirsvc.get("ProfD", Ci.nsIFile).path;
  function withStorage(principal, run) {
    Services.prefs.setBoolPref(CHECK, false);
    try {
      return run(
        Services.domStorageManager.createStorage(
          null,
          principal,
          principal,
          "",
          false,
        ),
      );
    } finally {
      Services.prefs.setBoolPref(CHECK, true);
    }
  }

  const sites = new Map();
  class Site {
    constructor(origin) {
      this.origin = origin;
      this.principal = Services.scriptSecurityManager.createContentPrincipal(
        Services.io.newURI(origin),
        {},
      );
      this.held = Date.now() + 15000;
      this.flushes = [];
      this.loading = new Set();
      this.ready = new Promise((resolve) => (this.resolve = resolve));
      // A slow or stopped Chromium must not make Firefox unusable.
      this.timer = later(() => this.open(), 5000);
      const box = new Cu.Sandbox(this.principal, {
        sandboxName: "Rune site data",
        wantComponents: false,
        wantGlobalProperties: ["indexedDB", "Blob", "File"],
      });
      this.box = box;
      const share = (name, run) =>
        Cu.exportFunction(run, box, { defineAs: name });
      share("hostSend", (json) => this.message(JSON.parse(json)));
      share("hostDelay", (ms, resolve) => {
        later(() => {
          if (!this.closed) resolve();
        }, ms);
      });
      share("hostRead", () =>
        withStorage(this.principal, (storage) => {
          const all = {};
          for (let i = 0; i < storage.length; i++) {
            const key = storage.key(i);
            all[JSON.stringify(key)] = JSON.stringify(storage.getItem(key));
          }
          return JSON.stringify(all);
        }),
      );
      share("hostWrite", (key, value) =>
        withStorage(this.principal, (storage) => {
          if (value === null) storage.removeItem(JSON.parse(key));
          else storage.setItem(JSON.parse(key), JSON.parse(value));
        }),
      );
      this.run = Cu.evalInSandbox(
        `${SITE_DATA_AGENT};siteDataAgent({
          indexedDB,
          local: { all: () => JSON.parse(hostRead()), set: hostWrite },
          send: (message) => hostSend(JSON.stringify(message)),
          delay: (ms) => new Promise((resolve) => hostDelay(ms, resolve)),
        })`,
        box,
      );
      this.directory =
        profile +
        "/storage/default/" +
        this.principal.originNoSuffix.replace(/[\/:*?"<>|\\]/g, "+") +
        "/idb";
    }
    open() {
      clearTimeout(this.timer);
      this.resolve();
    }
    message(message) {
      if ("error" in message)
        report(new Error(`Site data for ${this.origin}: ${message.error}`));
      else send({ site: this.origin, ...message });
      if ("seeded" in message || "snapshot" in message) {
        this.synced = true;
        this.open();
      }
      if ("flushed" in message) {
        this.flushes.shift()?.();
        if (this.leaving) this.close();
      }
    }
    receive(message) {
      if (message.skip) {
        this.skip = true;
        this.open();
        return;
      }
      this.run(JSON.stringify(message));
    }
    changed(part) {
      if (this.synced && !this.leaving) this.run(JSON.stringify({ scan: part }));
    }
    // There is no change event for another process's IndexedDB. SQLite touches
    // these files on every commit, including those made by workers.
    async poll() {
      if (!this.synced || this.leaving) return;
      const { IOUtils } = chrome() ?? {};
      if (!IOUtils) return;
      let stamp = "";
      try {
        for (const file of await IOUtils.getChildren(this.directory)) {
          const { lastModified, size, type } = await IOUtils.stat(file);
          if (type === "regular" && !file.endsWith("-shm"))
            stamp += `${file}:${lastModified}:${size};`;
        }
      } catch {}
      // The page may have written before the first look, so that counts too.
      if (this.stamp !== stamp) this.changed("databases");
      this.stamp = stamp;
    }
    flush() {
      if (!this.synced) return Promise.resolve();
      const done = new Promise((resolve) => this.flushes.push(resolve));
      this.run('{"flush":0}');
      return done;
    }
    leave() {
      if (this.leaving) return;
      this.leaving = true;
      if (this.synced) this.flush();
      else this.close();
    }
    close() {
      this.open();
      for (const resolve of this.flushes) resolve();
      if (sites.get(this.origin) === this) sites.delete(this.origin);
      send({ leave: this.origin });
      this.closed = true;
      Cu.nukeSandbox(this.box);
    }
  }

  // Storage in a cross-site frame has its own partition in both engines, with
  // incompatible rules. Share only what belongs to the site itself.
  function origins() {
    const open = new Map();
    for (const win of Services.wm.getEnumerator("navigator:browser"))
      for (const browser of win.gBrowser?.browsers ?? [])
        for (const context of browser.browsingContext?.getAllBrowsingContextsInSubtree() ??
          []) {
          const principal =
            context.currentWindowGlobal?.documentStoragePrincipal;
          if (
            principal?.isContentPrincipal &&
            /^https?:/.test(principal.originNoSuffix) &&
            !principal.originSuffix
          )
            open.set(principal.originNoSuffix, browser);
        }
    return open;
  }

  async function enter(origin) {
    let site = sites.get(origin);
    if (site?.leaving) {
      while (sites.get(origin) === site) await delay(20);
      site = sites.get(origin);
    }
    if (!site) {
      site = new Site(origin);
      sites.set(origin, site);
      send({ enter: origin });
    }
    site.held = Date.now() + 15000;
    await site.ready;
  }

  Services.obs.addObserver((channel) => {
    try {
      channel.QueryInterface(Ci.nsIHttpChannel);
      const info = channel.loadInfo;
      const type = info.externalContentPolicyType;
      const top = type === Ci.nsIContentPolicy.TYPE_DOCUMENT;
      if (
        (!top && type !== Ci.nsIContentPolicy.TYPE_SUBDOCUMENT) ||
        (!top && info.isThirdPartyContextToTopWindow)
      )
        return;
      const origin = channel.URI.prePath;
      const site = sites.get(origin);
      if (site && !site.leaving && (site.synced || site.skip)) {
        site.held = Date.now() + 15000;
        site.loading.add(channel);
        return;
      }
      // The page's first script must already see the other engine's data.
      channel.suspend();
      const resume = () => {
        try {
          channel.resume();
        } catch (error) {
          report(error);
        }
      };
      Promise.all([seeded, enter(origin)])
        .then(() => sites.get(origin)?.loading.add(channel))
        .then(resume, resume);
    } catch (error) {
      report(error);
    }
  }, "http-on-modify-request");

  // localStorage changes are visible only inside the process that made them.
  Services.mm.addMessageListener("rune:storage", ({ target }) => {
    for (const [origin, browser] of origins())
      if (browser === target) sites.get(origin)?.changed("local");
  });
  Services.mm.loadFrameScript(
    "data:application/javascript," +
      encodeURIComponent(`{
        const timer = Cc["@mozilla.org/timer;1"].createInstance(Ci.nsITimer);
        let waiting = false;
        const observer = () => {
          if (waiting) return;
          waiting = true;
          timer.initWithCallback(() => {
            waiting = false;
            try { sendAsyncMessage("rune:storage"); } catch {}
          }, 50, Ci.nsITimer.TYPE_ONE_SHOT);
        };
        Services.obs.addObserver(observer, "dom-storage2-changed");
        addEventListener("unload", (event) => {
          if (event.target === globalThis)
            Services.obs.removeObserver(observer, "dom-storage2-changed");
        });
      }`),
    true,
  );

  setInterval(() => {
    if (!sites.size) return;
    const open = origins();
    const now = Date.now();
    for (const [origin, site] of sites) {
      if (open.has(origin)) site.held = Math.max(site.held, now + 5000);
      // A slow server can take longer than that to send its page.
      for (const channel of site.loading)
        if (channel.isPending()) site.held = now + 15000;
        else site.loading.delete(channel);
      if (site.held < now) site.leave();
      else site.poll().catch(report);
    }
  }, 400);

  let seedCookies;
  const seeded = new Promise((resolve) => (seedCookies = resolve));
  later(seedCookies, 5000);

  return {
    seeded,
    receive(message) {
      if ("cookie" in message) applyCookie(message.cookie);
      else if ("observe" in message)
        send({ cookies: Services.cookies.cookies.map(describe).filter(Boolean) });
      else if ("ready" in message) seedCookies();
      else if ("site" in message) sites.get(message.site)?.receive(message);
      else if ("flush" in message)
        Promise.all([...sites.values()].map((site) => site.flush())).then(() =>
          send({ flushed: message.flush }),
        );
      else if ("reset" in message) {
        // Policy changed. Ask again about every open site.
        for (const [origin, site] of sites) {
          site.skip = false;
          if (!site.leaving) send({ enter: origin });
        }
      }
    },
  };
}
