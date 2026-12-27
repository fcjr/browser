// Rune owns the toolbar, the prompts and the list of extensions. Gecko runs
// them, and draws their popups over the page.
function startExtensions({ send, active, owned, open }) {
  const { AddonManager } = ChromeUtils.importESModule(
    "resource://gre/modules/AddonManager.sys.mjs",
  );
  const { ExtensionParent } = ChromeUtils.importESModule(
    "resource://gre/modules/ExtensionParent.sys.mjs",
  );
  const { ExtensionsUI } = ChromeUtils.importESModule(
    "resource:///modules/ExtensionsUI.sys.mjs",
  );
  const { setTimeout } = ChromeUtils.importESModule(
    "resource://gre/modules/Timer.sys.mjs",
  );
  const { apiManager, IconDetails } = ExtensionParent;
  // Rune's IDs by add-on ID.
  const ids = new Map();
  const requests = new Map();
  let token = 0;

  const extension = (id) => {
    const gecko = [...ids].find(([, value]) => value === id)?.[0];
    return gecko && WebExtensionPolicy.getByID(gecko)?.extension;
  };
  const action = (id) => {
    const target = extension(id);
    return target && apiManager.global.browserActionFor?.(target)?.action;
  };

  const loaded = (id, error = null) =>
    send(0, { Extension: { Loaded: { id, error } } });
  // Gecko copies the file, so remember which one each add-on came from.
  const stamp = (gecko) => "rune.extensions." + gecko;

  async function load({ id, gecko, path, enabled }) {
    ids.set(gecko, id);
    try {
      let addon = await AddonManager.getAddonByID(gecko);
      if (!enabled) return void (await addon?.disable());
      const file = Cc["@mozilla.org/file/local;1"].createInstance(Ci.nsIFile);
      file.initWithPath(path);
      const current = file.fileSize + "/" + file.lastModifiedTime;
      if (
        !addon ||
        Services.prefs.getCharPref(stamp(gecko), "") !== current
      ) {
        const install = await AddonManager.getInstallForFile(file);
        if (!install || install.error)
          throw Error("Firefox can’t read this extension");
        if (install.addon?.id !== gecko) throw Error("Its ID has changed");
        if (!install.addon.isCompatible)
          throw Error("It needs another version of Firefox");
        addon = await install.install();
        Services.prefs.setCharPref(stamp(gecko), current);
      }
      if (addon.userDisabled) await addon.enable();
      if (!addon.isActive) throw Error("Firefox blocked this extension");
      loaded(id);
    } catch (error) {
      Cu.reportError(error);
      loaded(id, error?.message || "Firefox could not load it");
    }
    refresh();
  }

  async function sync(packages) {
    await apiManager.lazyInit();
    // Some are already running, from the last time Firefox started.
    for (const { id, gecko } of packages) ids.set(gecko, id);
    connect();
    const wanted = new Set(packages.map((each) => each.gecko));
    for (const addon of await AddonManager.getAddonsByTypes(["extension"]))
      if (
        addon.scope === AddonManager.SCOPE_PROFILE &&
        !addon.isBuiltin &&
        !wanted.has(addon.id)
      )
        await remove(addon);
    await Promise.all(packages.map(load));
  }

  async function remove(addon) {
    Services.prefs.clearUserPref(stamp(addon.id));
    await addon.uninstall();
  }

  async function unload(id, forget) {
    const gecko = [...ids].find(([, value]) => value === id)?.[0];
    const addon = gecko && (await AddonManager.getAddonByID(gecko));
    if (!addon) return;
    if (!forget) return addon.disable();
    ids.delete(gecko);
    await remove(addon);
  }

  // Every tab has its own window. Treat the one that Rune shows as the front
  // window, and hide the windows that Rune has not used yet.
  function connect() {
    const { windowTracker, tabTracker } = apiManager.global;
    const front = { get: () => active()?.win ?? null, configurable: true };
    Object.defineProperty(windowTracker, "topWindow", front);
    Object.defineProperty(windowTracker, "topNonPBWindow", front);
    windowTracker.getTopNormalWindow = () => active()?.win ?? null;
    const windows = windowTracker.browserWindows;
    windowTracker.browserWindows = function* (incomplete) {
      for (const win of windows.call(this, incomplete))
        // Gecko adds its listeners through the complete list.
        if (incomplete || owned(win)) yield win;
    };
    activated = (page) => tabTracker.emitActivated(page.target._tab);
    apiManager.global.openOptionsPage = async (target) => {
      const page = target.optionsPageProperties?.page;
      if (!page) throw { message: "No options page" };
      open(page, false);
    };
    apiManager.on("ready", (_, target) => watch(target));
    for (const policy of WebExtensionPolicy.getActiveExtensions())
      if (policy.extension) watch(policy.extension);
  }
  let activated = () => {};

  const watched = new WeakSet();
  function watch(target) {
    const button = apiManager.global.browserActionFor?.(target)?.action;
    if (!button || !ids.has(target.id) || watched.has(button)) return;
    watched.add(button);
    const update = button.updateOnChange;
    button.updateOnChange = function (...args) {
      refresh();
      return update.apply(this, args);
    };
    refresh();
  }

  // An extension can change its badge many times in one task.
  let pending;
  function refresh() {
    pending ??= setTimeout(() => {
      pending = null;
      const page = active();
      if (page) for (const id of ids.values()) report(page, id);
    }, 16);
  }

  const drawings = new Map();
  function draw(win, url) {
    let drawing = drawings.get(url);
    if (drawing) return drawing;
    if (drawings.size > 200) drawings.clear();
    drawing = (async () => {
      const image = new win.Image();
      image.src = url;
      await image.decode();
      const canvas = win.document.createElementNS(
        "http://www.w3.org/1999/xhtml",
        "canvas",
      );
      canvas.width = canvas.height = 32;
      const context = canvas.getContext("2d");
      context.imageSmoothingQuality = "high";
      context.drawImage(image, 0, 0, 32, 32);
      const { data } = context.getImageData(0, 0, 32, 32);
      return win.btoa(String.fromCharCode(...data));
    })().catch((error) => {
      Cu.reportError(error);
      return "";
    });
    drawings.set(url, drawing);
    return drawing;
  }

  async function report(page, id) {
    const button = action(id);
    if (!button) return;
    const tab = page.target._tab;
    const data = button.getContextData(tab);
    const { icon: url } = IconDetails.getPreferredIcon(
      data.icon ?? {},
      button.extension,
      32,
    );
    const state = {
      id,
      title: data.title ?? "",
      badge: data.badgeText ?? "",
      color: [...(data.badgeBackgroundColor ?? [0, 0, 0])].slice(0, 3),
      enabled: !!button.isShownForTab(tab),
      icon: "",
    };
    const turn = (page.turn = (page.turn ?? 0) + 1);
    (page.turns ??= new Map()).set(id, turn);
    state.icon = await draw(page.win, url);
    // A later report may have been faster to draw.
    if (page.closed || page.turns.get(id) !== turn) return;
    const text = JSON.stringify(state);
    page.actions ??= new Map();
    if (page.actions.get(id) === text) return;
    page.actions.set(id, text);
    page.send({ Extension: { Action: state } });
  }

  function click(page, { id, x }) {
    page.popup?.close();
    const button = action(id);
    const url = button?.triggerClickOrPopup(page.target._tab, {
      button: 0,
      modifiers: [],
    });
    if (url) page.popup = new Popup(page, id, button.extension, url, x);
  }

  // Modelled on Firefox's BasePopup, without its panel. A panel would be a
  // separate native window that Rune cannot show.
  class Popup {
    constructor(page, id, target, url, x) {
      this.page = page;
      this.x = x;
      this.extension = target;
      const { document } = page.win;
      this.frame = document.createElementNS(
        "http://www.w3.org/1999/xhtml",
        "div",
      );
      this.frame.style.cssText =
        "position:fixed;z-index:2;top:4px;left:0;overflow:hidden;visibility:hidden;" +
        "width:320px;height:200px;box-sizing:content-box;border-radius:9px;background:#fff;" +
        "border:1px solid rgb(0 0 0 / .14);box-shadow:0 5px 18px rgb(0 0 0 / .2)";
      const browser = document.createXULElement("browser");
      this.browser = browser;
      for (const [name, value] of Object.entries({
        type: "content",
        disableglobalhistory: "true",
        messagemanagergroup: "webext-browsers",
        "webextension-view-type": "popup",
        constrainpopups: "false",
        initialBrowsingContextGroupId: target.policy.browsingContextGroupId,
        remote: "true",
        remoteType: target.remoteType,
        maychangeremoteness: "true",
        style: "display:block;width:100%;height:100%",
      }))
        browser.setAttribute(name, value);
      browser.addEventListener("DOMWindowClose", (event) => {
        event.preventDefault();
        this.close();
      });
      browser.addEventListener("DidChangeBrowserRemoteness", () =>
        this.prepare(),
      );
      target.callOnClose(this);
      // The message manager follows this event, in the next microtask.
      new Promise((resolve) =>
        browser.addEventListener("XULFrameLoaderCreated", resolve, {
          once: true,
        }),
      ).then(() => {
        if (this.closed) return;
        this.prepare();
        browser.fixupAndLoadURIString(url, {
          triggeringPrincipal: target.principal,
        });
      });
      this.frame.append(browser);
      document.documentElement.append(this.frame);
      this.shown = () =>
        page.send({ Extension: { PopupShown: id } });
    }
    prepare() {
      apiManager.emit("extension-browser-inserted", this.browser);
      const mm = this.browser.messageManager;
      mm.addMessageListener("Extension:BrowserResized", this);
      mm.addMessageListener("Extension:BrowserBackgroundChanged", this);
      mm.loadFrameScript(
        "chrome://extensions/content/ext-browser-content.js",
        false,
        true,
      );
      mm.sendAsyncMessage("Extension:InitBrowser", {
        allowScriptsToClose: true,
        blockParser: false,
        fixedWidth: false,
        maxWidth: Math.min(800, this.page.width - 10),
        maxHeight: Math.min(600, this.page.height - 12),
        stylesheets: [],
      });
    }
    receiveMessage({ name, data }) {
      if (this.closed) return;
      const { style } = this.frame;
      if (name === "Extension:BrowserBackgroundChanged") {
        style.background = data.background || "#fff";
        return;
      }
      const width = Math.min(data.width, this.page.width - 10);
      const height = Math.min(data.height, this.page.height - 12);
      const left = Math.min(this.x + 16 - width, this.page.width - width - 6);
      style.left = Math.max(4, left) + "px";
      style.width = width + "px";
      style.height = height + "px";
      if (!this.shown) return;
      style.visibility = "visible";
      this.focus();
      this.shown();
      this.shown = null;
    }
    focus() {
      this.browser.focus();
      this.browser.messageManager?.sendAsyncMessage("Extension:GrabFocus", {});
    }
    contains(x, y) {
      const { left, right, top, bottom } = this.frame.getBoundingClientRect();
      return x >= left && x < right && y >= top && y < bottom;
    }
    close() {
      if (this.closed) return;
      this.closed = true;
      this.extension.forgetOnClose(this);
      this.frame.remove();
      if (this.page.popup === this) this.page.popup = null;
      this.page.send({ Extension: "PopupHidden" });
      if (this.page.visible) this.page.browser.focus();
    }
  }

  // Firefox would ask in a doorhanger that nobody can see.
  const observe = ExtensionsUI.observe;
  ExtensionsUI.observe = function (subject, topic, data) {
    const { id, name, permissions, resolve } = subject?.wrappedJSObject ?? {};
    if (topic !== "webextension-optional-permission-prompt" || !ids.has(id))
      return observe.call(this, subject, topic, data);
    const { msgs } = this._buildStrings({
      type: "optional",
      addon: { name },
      permissions,
    });
    if (!msgs.length) return resolve(true);
    requests.set(++token, resolve);
    send(0, {
      Extension: {
        Permission: { token, id: ids.get(id), warnings: [...msgs] },
      },
    });
  };

  // Gecko reports a link to an add-on only after someone clicked it.
  Services.obs.addObserver(({ wrappedJSObject: { browser } }) => {
    const page = active();
    if (page?.browser === browser) page.send({ Extension: "Install" });
  }, "addon-install-disabled");

  let queue = Promise.resolve();
  const then = (job) => {
    queue = queue.then(job).catch(Cu.reportError);
    return queue;
  };
  return {
    // Resolves once every extension in Rune's list is running.
    get ready() {
      return queue;
    },
    refresh,
    selected(page) {
      activated(page);
      refresh();
    },
    receive(page, command) {
      const [name, value] =
        typeof command === "string" ? [command] : Object.entries(command)[0];
      if (name === "Sync") then(() => sync(value));
      else if (name === "Load") then(() => load(value));
      else if (name === "Unload") then(() => unload(value.id, value.remove));
      else if (name === "Options") {
        const target = extension(value);
        if (target) apiManager.global.openOptionsPage(target);
      } else if (name === "Permit") {
        requests.get(value[0])?.(value[1]);
        requests.delete(value[0]);
      } else if (name === "Click") click(page, value);
      else if (name === "Dismiss") page.popup?.close();
    },
  };
}
