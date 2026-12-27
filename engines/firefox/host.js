// Runs in Firefox's parent process, in the pinned Juggler startup module.
// The only command source is the pair of file descriptors inherited from Rune.
function startRune(registry) {
  const { PageHandler } = ChromeUtils.importESModule(
    "chrome://juggler/content/protocol/PageHandler.js",
  );
  const pipe = Cc["@mozilla.org/juggler/remotedebuggingpipe;1"].getService(
    Ci.nsIRemoteDebuggingPipe,
  );
  function nativeBridge() {
    if (Cc["@mozilla.org/gfx/info;1"].getService(Ci.nsIGfxInfo).isHeadless)
      return null;
    const { ctypes } = ChromeUtils.importESModule(
      "resource://gre/modules/ctypes.sys.mjs",
    );
    const path = Services.dirsvc.get("XREExeF", Ci.nsIFile).parent;
    path.append("librune.dylib");
    const lib = ctypes.open(path.path);
    const { default_abi: abi, double, char, uint32_t } = ctypes;
    if (!lib.declare("rune_setup", abi, ctypes.bool)())
      throw Error("Cannot initialize Firefox layers");
    // Software capture may have saved an emulated scale in this profile.
    Services.prefs.clearUserPref("layout.css.devPixelsPerPx");
    return {
      lib,
      screen: lib.declare("rune_screen", abi, double, char.ptr, double),
      cursor: lib.declare("rune_cursor", abi, ctypes.int),
      layer: lib.declare("rune_layer", abi, uint32_t, char.ptr, double, double),
    };
  }
  let native;
  try {
    native = nativeBridge();
  } catch (error) {
    Cu.reportError(error);
    Services.startup.quit(Ci.nsIAppStartup.eForceQuit);
    return;
  }
  const { BrowserDOMWindow } = ChromeUtils.importESModule(
    "resource:///modules/BrowserDOMWindow.sys.mjs",
  );
  // Rune owns the tabs, so Firefox reports where a link should open and then
  // cancels its own. The page sees a blocked popup.
  class Links extends BrowserDOMWindow {
    constructor(page) {
      super(page.win);
      this.page = page;
    }
    open(uri, where, method, args) {
      if (where === Ci.nsIBrowserDOMWindow.OPEN_PRINT_BROWSER)
        return super[method](...args);
      if (uri) this.page.link(uri.spec, false);
      throw Components.Exception("", Cr.NS_ERROR_ABORT);
    }
    createContentWindow(...args) {
      return this.open(args[0], args[2], "createContentWindow", args);
    }
    openURI(...args) {
      return this.open(args[0], args[2], "openURI", args);
    }
    createContentWindowInFrame(...args) {
      return this.open(args[0], args[2], "createContentWindowInFrame", args);
    }
    openURIInFrame(...args) {
      return this.open(args[0], args[2], "openURIInFrame", args);
    }
  }
  // Gecko's nsCursor values. Rune shows an arrow for the rest.
  const pointers = {
    2: "Text",
    3: "Hand",
    4: "Vertical",
    5: "Vertical",
    6: "Horizontal",
    7: "Horizontal",
    13: "Move",
    19: "Grab",
    20: "Grabbing",
    24: "NotAllowed",
    25: "Column",
    26: "Row",
    27: "NotAllowed",
    28: "Text",
    32: "Vertical",
    33: "Horizontal",
  };
  const { setTimeout, clearTimeout } = ChromeUtils.importESModule(
    "resource://gre/modules/Timer.sys.mjs",
  );
  const tabs = new Map();
  const targets = new Map();
  const openWindow = async () => targets.get(await registry.newPage({}));
  const send = (id, event) => pipe.sendMessage(JSON.stringify([id, event]));
  const siteData =
    Services.env.get("BROWSER_SITE_DATA") === "1"
      ? startSiteData((event) => send(0, event))
      : null;
  const ready = registry
    .defaultContext()
    .setDownloadOptions({ behavior: "cancel" });

  // Opening a window takes most of a new tab's time, so keep one ready. The
  // first opens while site data is still being copied.
  let spare = native ? ready.then(openWindow) : null;
  // The spare page, once it is ready.
  let standby = null;
  spare?.then((page) => (standby = page), Cu.reportError);
  // An extension needs its new tab at once, so give it the spare window. Rune
  // then sends the same address back, and that tab gets this page.
  const reserved = new Map();
  function reserve(page, url) {
    page.reserved = true;
    reserved.set(url, page);
    send(0, { Open: { url, background: false } });
    setTimeout(() => {
      if (!page.id) page.target.close();
    }, 10000);
  }
  let current = null;
  const extensions = startExtensions({
    send,
    active: () => (current && !current.closed ? current : null),
    owned: (win) =>
      [...targets.values()].some(
        (page) => page.win === win && (page.id || page.reserved),
      ),
    open: (url, background) => send(0, { Open: { url, background } }),
  });
  let lastInput = 0;
  let chore;
  // Each tab's window has its own renderer, which keeps its textures while the
  // tab is hidden. Memory pressure frees them, and "no-forward" spares pages.
  // Both chores block Gecko for a moment, so wait for a break in the input.
  function tidy() {
    if (!native || chore) return;
    chore = setTimeout(() => {
      chore = null;
      // A new window takes the keyboard from an open Toolbox.
      const tools = [...targets.values()].some((page) => page.toolbox);
      const open = !spare && !tools && tabs.size;
      if (ChromeUtils.now() - lastInput < (open ? 1000 : 10000)) return tidy();
      if (open) {
        spare = openWindow();
        spare.then((page) => {
          standby = page;
          tidy();
        }, Cu.reportError);
      } else
        Services.obs.notifyObservers(
          null,
          "memory-pressure",
          "low-memory-no-forward",
        );
    }, 2000);
  }

  class Page {
    constructor(target) {
      this.target = target;
      this.browser = target.linkedBrowser();
      this.win = target._window;
      this.ready = new Promise((resolve) => (this.resolve = resolve));
      this.handler = new PageHandler(
        target,
        { emitEvent: (name, event) => this.event(name, event) },
        target.channel(),
      );
      // Page.dispatchMouseEvent ends a drag that this reports.
      this.unlistenDrag = helper.on(
        this.handler._pageEventSink,
        "juggler-drag-finalized",
        (event) => (this.handler._isDragging = event.dragSessionStarted),
      );
      this.sequence = 0;
      this.zoom = 1;
      this.buttons = 0;
    }
    send(event) {
      if (this.id && !this.closed) send(this.id, event);
    }
    event(name, event) {
      if (name === "Page.ready") this.resolve();
      if (name === "Page.crashed") {
        if (this.id) this.send("RendererGone");
        else this.target.close();
      }
      if (name === "Page.dialogOpened")
        this.target.dialog(event.dialogId)?.dismiss();
      if (name === "Page.screencastFrame") {
        if (this.visible && !this.closed)
          pipe.sendMessage("J" + this.id + ":" + event.data);
        else this.target.screencastFrameAck();
      }
    }
    // Juggler waits for the page to answer every event, so a busy page holds up
    // all later input. Gecko already keeps mouse events in order, so just send
    // them. Keys take another route and wait for the last click.
    mouse(type, x, y, button, clickCount, modifiers, done) {
      const rect = this.browser.getBoundingClientRect();
      this.win.synthesizeMouseEvent(
        type,
        x + rect.x,
        y + rect.y,
        {
          button,
          buttons: this.buttons,
          clickCount,
          modifiers,
          pressure: 0,
          inputSource: this.win.MouseEvent.MOZ_SOURCE_MOUSE,
          identifier: this.target._mousePointerId,
        },
        {
          isDOMEventSynthesized: true,
          isWidgetEventSynthesized: false,
          isAsyncEnabled: false,
        },
        done,
      );
    }
    pointer() {
      if (!this.visible || this.closed) return;
      const shape = pointers[native.cursor()] ?? "Default";
      if (shape !== this.shape) this.send({ Pointer: shape });
      this.shape = shape;
    }
    link(url, background) {
      const own = this.browser.currentURI.schemeIs("moz-extension");
      if (/^https?:/.test(url) || (own && url.startsWith("moz-extension:")))
        this.send({ Open: { url, background } });
    }
    // Extensions open, select and close tabs through this window's tab strip.
    adoptTabs() {
      const { gBrowser } = this.win;
      const own = this.target._tab;
      const { addTab, removeTab } = gBrowser;
      const strip = Object.getOwnPropertyDescriptor(
        Object.getPrototypeOf(gBrowser),
        "selectedTab",
      );
      gBrowser.addTab = (url, options) => {
        const page = standby;
        if (!page || !targets.has(page.target.id())) {
          // This one closes again, but the address still gets its tab.
          send(0, { Open: { url, background: false } });
          return addTab.call(gBrowser, url, options);
        }
        spare = standby = null;
        reserve(page, Services.io.newURI(url).spec);
        return page.target._tab;
      };
      gBrowser.removeTab = (tab, options) => {
        if (tab === own && this.id && !this.closed) this.send("Closed");
        else removeTab.call(gBrowser, tab, options);
      };
      Object.defineProperty(gBrowser, "selectedTab", {
        configurable: true,
        get: () => strip.get.call(gBrowser),
        set: (tab) => {
          if (tab !== own) return;
          strip.set.call(gBrowser, tab);
          if (this.id && !this.visible) this.send({ Extension: "Select" });
        },
      });
    }
    async open(id, url, size) {
      this.id = id;
      await this.ready;
      this.adoptTabs();
      this.win.browserDOMWindow = new Links(this);
      // Command clicks and middle clicks arrive here.
      this.win.openLinkIn = (link, where) => this.link(link, where === "tab");
      const b = this.browser;
      if (native)
        this.handle = String(
          this.win.docShell.treeOwner.QueryInterface(Ci.nsIBaseWindow)
            .nativeHandle,
        );
      // Firefox may add toolbars and notification rows after restoring a
      // profile. Keep the browser (including its docked Toolbox) at the
      // window origin so those changes cannot invalidate the capture crop.
      this.win.document.getElementById("navigator-toolbox").style.opacity = "0";
      const content = this.win.document.getElementById("browser");
      content.style.setProperty("position", "fixed", "important");
      content.style.setProperty("inset", "0", "important");
      content.style.setProperty("z-index", "1", "important");
      const progress = {
        QueryInterface: ChromeUtils.generateQI([
          Ci.nsIWebProgressListener,
          Ci.nsISupportsWeakReference,
        ]),
        onLocationChange: (web, request, uri, flags) => {
          if (!web.isTopLevel) return;
          this.popup?.close();
          // Rune shows an arrow until the mouse moves over the new page.
          this.shape = null;
          const sh = b.browsingContext.sessionHistory;
          const total = Math.max(1, Math.min(50, sh?.count ?? 1));
          const index = Math.max(
            0,
            Math.min(
              total - 1,
              (sh?.index ?? 0) - Math.max(0, (sh?.count ?? 0) - 50),
            ),
          );
          const post =
            request instanceof Ci.nsIHttpChannel &&
            request.requestMethod === "POST";
          this.send({
            Address: {
              url: uri.spec,
              sequence: ++this.sequence,
              index,
              total,
              post,
              traversal: !!this.traversal,
              reload: !!this.reload,
              same_document: !!(
                flags & Ci.nsIWebProgressListener.LOCATION_CHANGE_SAME_DOCUMENT
              ),
            },
          });
          this.traversal = this.reload = false;
        },
        onStateChange: (web, request, flags) => {
          if (!web.isTopLevel) return;
          if (flags & Ci.nsIWebProgressListener.STATE_START)
            this.send({ Loading: true });
          if (flags & Ci.nsIWebProgressListener.STATE_STOP) {
            this.send({ Loading: false });
            this.title();
          }
        },
      };
      this.unlisten = helper.addProgressListener(
        b,
        progress,
        Ci.nsIWebProgress.NOTIFY_LOCATION |
          Ci.nsIWebProgress.NOTIFY_STATE_WINDOW,
      );
      this.title = () =>
        this.send({
          Title: (b.contentTitle || b.currentURI.spec).slice(0, 2048),
        });
      this.titleObserver = new this.win.MutationObserver(this.title);
      this.titleObserver.observe(this.target._tab, {
        attributes: true,
        attributeFilter: ["label"],
      });
      await this.resize(size);
      // Wait for chrome layout to paint before requesting the first frame.
      await new Promise((resolve) =>
        this.win.requestAnimationFrame(() =>
          this.win.requestAnimationFrame(resolve),
        ),
      );
      await this.show(true);
      this.navigate(url);
    }
    navigate(url) {
      const uri = Services.io.newURI(url);
      if (
        url !== "about:blank" &&
        !["http", "https", "moz-extension"].includes(uri.scheme)
      )
        throw new Error("Unsupported Firefox address");
      this.browser.browsingContext.loadURI(uri, {
        triggeringPrincipal:
          Services.scriptSecurityManager.getSystemPrincipal(),
        loadFlags: Ci.nsIWebNavigation.LOAD_FLAGS_IS_LINK,
      });
    }
    async resize([width, height, scale]) {
      if (
        this.width === width &&
        this.height === height &&
        this.scale === scale
      )
        return;
      this.width = width;
      this.height = height;
      this.scale = scale;
      if (native) {
        scale = native.screen(this.handle, scale);
        if (!scale) throw Error("Missing Firefox window");
      } else {
        this.target.stopScreencast();
        if (this.win.devicePixelRatio !== scale)
          Services.prefs.setCharPref(
            "layout.css.devPixelsPerPx",
            String(scale),
          );
      }
      await this.target.setViewportSize({ width, height }, scale);
      if (this.toolbox) this.browser.style.removeProperty("height");
    }
    async show(visible) {
      const changed = this.visible !== visible;
      this.visible = visible;
      if (native && changed) this.browser.docShellIsActive = visible;
      if (visible && current !== this) {
        current = this;
        extensions.selected(this);
      }
      if (!visible) {
        this.popup?.close();
        this.buttons = 0;
        tidy();
        if (!native) this.target.stopScreencast();
        return;
      }
      if (changed) this.win.focus();
      if (this.pendingSize) {
        await this.resize(this.pendingSize);
        this.pendingSize = null;
      }
      if (native) {
        const rect = this.browser.getBoundingClientRect();
        let context = native.layer(this.handle, rect.x, rect.y);
        // The first compositor transaction may follow the first layout.
        for (let i = 0; !context && i < 30; i++) {
          await new Promise((resolve) =>
            this.win.requestAnimationFrame(resolve),
          );
          context = native.layer(this.handle, rect.x, rect.y);
        }
        if (!context) throw Error("Could not acquire Firefox compositor layer");
        if (context !== this.context) this.send({ LayerContext: context });
        this.context = context;
        return;
      }
      await this.target.startScreencast({
        width: Math.max(10, Math.round(this.width * this.scale)),
        height: Math.max(10, Math.round(this.height * this.scale)),
        quality: 93,
      });
    }
    async showTools(action) {
      const { require } = ChromeUtils.importESModule(
        "resource://devtools/shared/loader/Loader.sys.mjs",
      );
      const { gDevTools } = require("devtools/client/framework/devtools");
      const tab = this.target._tab;
      if (!action && gDevTools.getToolboxForTab(tab)) {
        await gDevTools.closeToolboxForTab(tab);
        this.browser.focus();
        return;
      }
      const toolbox = await gDevTools.showToolboxForTab(tab, {
        hostType: "bottom",
        toolId: action === "Console" ? "webconsole" : "inspector",
      });
      if (action === "Picker") await toolbox.nodePicker.togglePicker();
      if (this.toolbox === toolbox) return;
      this.toolbox = toolbox;
      this.browser.style.removeProperty("height");
      toolbox.once("destroyed", () => {
        this.toolbox = null;
        this.browser.style.height = this.height + "px";
      });
    }

    find(query) {
      const finder = this.browser.finder;
      if (!this.findListener) {
        this.findListener = {
          onFindResult() {},
          onMatchesCountResult: (result) => {
            if (this.query && this.query.text === result.searchString) {
              this.send({
                FindResult: {
                  request: this.query.request,
                  active: Math.max(0, result.current),
                  count: result.total < 0 ? result.limit : result.total,
                  selection: [0, 0, 0, 0],
                },
              });
            }
          },
        };
        finder.addResultListener(this.findListener);
      }
      const again = this.query?.text === query.text;
      this.query = query;
      if (again) finder.findAgain(query.text, !query.forward, false, false);
      else finder.fastFind(query.text, false, false);
    }
    async command(cmd, arg) {
      const b = this.browser;
      switch (cmd) {
        case "Inspect":
          await this.showTools();
          break;
        case "DevTools":
          await this.showTools(arg);
          break;
        case "Find":
          this.find(arg);
          break;
        case "StopFinding":
          this.query = null;
          b.finder.removeSelection(false);
          break;
        case "Close":
          this.popup?.close();
          this.closed = true;
          if (this.findListener)
            b.finder.removeResultListener(this.findListener);
          try {
            this.unlisten?.();
          } finally {
            this.titleObserver?.disconnect();
            tidy();
            this.target.stopScreencast();
            this.target.close();
          }
          break;
        case "Extension":
          extensions.receive(this, arg);
          break;
        case "Navigate":
          this.navigate(arg);
          break;
        case "Back":
          if (b.canGoBack) {
            this.traversal = true;
            b.goBack();
          }
          break;
        case "Forward":
          if (b.canGoForward) {
            this.traversal = true;
            b.goForward();
          }
          break;
        case "Reload":
        case "ReloadIgnoreCache":
          this.reload = true;
          b.reloadWithFlags(
            cmd === "Reload" ? 0 : Ci.nsIWebNavigation.LOAD_FLAGS_BYPASS_CACHE,
          );
          break;
        case "Stop":
          b.stop();
          break;
        case "Focus":
          if (arg) (this.popup ?? b).focus();
          else b.blur();
          break;
        case "Visible":
          await this.show(arg);
          break;
        case "Resize":
          // A hidden docShell cannot finish Juggler's viewport wait. Defer
          // reflow until the Visible command has reactivated this tab.
          if (!this.visible) {
            this.pendingSize = arg;
          } else {
            await this.resize(arg);
            await this.show(true);
          }
          break;
        case "SetMuted":
          if (arg) b.mute();
          else b.unmute();
          break;
        case "ZoomIn":
        case "ZoomOut":
        case "ZoomReset":
          this.zoom =
            cmd === "ZoomReset"
              ? 1
              : Math.min(
                  5,
                  Math.max(0.3, this.zoom * (cmd === "ZoomIn" ? 1.1 : 1 / 1.1)),
                );
          await this.target.setZoom(this.zoom);
          break;
        case "Move":
        case "Button": {
          const [x, y, up, press] = arg;
          const button = press?.middle ? 1 : 0;
          if (press) this.buttons = up ? 0 : button ? 4 : 1;
          const clickCount = press?.clicks ?? 0;
          // Gecko's nsIDOMWindowUtils modifier bits.
          const modifiers =
            (press?.alt ? 1 : 0) |
            (press?.ctrl ? 2 : 0) |
            (press?.shift ? 4 : 0) |
            (press?.meta ? 8 : 0);
          const type =
            cmd === "Move" ? "mousemove" : up ? "mouseup" : "mousedown";
          const inTools =
            this.popup?.contains(x, y) ||
            (this.toolbox &&
              y >= b.closest(".browserStack").getBoundingClientRect().height);
          if (type === "mousedown") {
            this.target.ensureContextMenuClosed();
            if (this.popup && !this.popup.contains(x, y)) this.popup.close();
          }
          // Dragging a link or selection starts a drag session, which Juggler
          // carries out. The page reports it before answering that move.
          if (type === "mouseup" && !inTools) await this.dragged;
          this.dragged = null;
          if (this.handler._isDragging && !inTools)
            await this.handler["Page.dispatchMouseEvent"]({
              x,
              y,
              button,
              buttons: this.buttons,
              modifiers,
              type,
              clickCount,
            });
          else if (type === "mousemove" && this.buttons && !inTools)
            this.dragged = new Promise((done) =>
              this.mouse(type, x, y, button, clickCount, modifiers, done),
            );
          else if (press && !inTools)
            this.clicked = new Promise((done) =>
              this.mouse(type, x, y, button, clickCount, modifiers, done),
            );
          else this.mouse(type, x, y, button, clickCount, modifiers);
          if (inTools) break;
          if (native) {
            this.pointer();
            // The page process can report its cursor just after the event.
            this.win.clearTimeout(this.pointerTimer);
            this.pointerTimer = this.win.setTimeout(() => this.pointer(), 50);
          }
          break;
        }
        case "Wheel": {
          const [x, y, dx, dy] = arg;
          const rect = b.getBoundingClientRect();
          // Gecko takes positions in CSS pixels but deltas in device pixels.
          const scale = this.win.devicePixelRatio;
          this.win.windowUtils.sendWheelEvent(
            x + rect.x,
            y + rect.y,
            -dx * scale,
            -dy * scale,
            0,
            this.win.WheelEvent.DOM_DELTA_PIXEL,
            0,
            Math.trunc(-dx),
            Math.trunc(-dy),
            0,
          );
          break;
        }
        case "Key": {
          const [rawCode, ch] = arg;
          const special = {
            8: "Backspace",
            9: "Tab",
            13: "Enter",
            27: "Escape",
            37: "ArrowLeft",
            38: "ArrowUp",
            39: "ArrowRight",
            40: "ArrowDown",
            46: "Delete",
          };
          const text = ch >= 32 ? String.fromCharCode(ch) : "";
          // Rune passes ASCII for printable punctuation. As virtual keys,
          // 39 and 46 mean Right and Delete. Let Gecko infer those codes.
          const keyCode = text && !/^[a-z0-9 ]$/i.test(text) ? 0 : rawCode;
          const key = text || special[keyCode];
          if (!key) break;
          const code = /^[a-z]$/i.test(text)
            ? "Key" + text.toUpperCase()
            : text
              ? ""
              : key;
          const focused = this.popup ? this.win : Services.focus.focusedWindow;
          if (
            this.popup ||
            (this.toolbox &&
              focused?.browsingContext.topChromeWindow === this.win &&
              focused.location.protocol === "chrome:" &&
              focused.location.host === "devtools")
          ) {
            const tip = Cc[
              "@mozilla.org/text-input-processor;1"
            ].createInstance(Ci.nsITextInputProcessor);
            if (tip.beginInputTransactionForTests(focused)) {
              const event = new this.win.KeyboardEvent("", {
                key,
                code,
                keyCode,
              });
              tip.keydown(event, 0);
              tip.keyup(event, 0);
            }
            break;
          }
          // A page paused in the debugger never answers the click. Don't let it
          // hold up the click that resumes it.
          if (this.clicked)
            await Promise.race([
              this.clicked,
              new Promise((resolve) => setTimeout(resolve, 1000)),
            ]);
          this.clicked = null;
          for (const type of ["keydown", "keyup"])
            await this.handler["Page.dispatchKeyEvent"]({
              type,
              key,
              code,
              keyCode,
              location: 0,
              repeat: false,
              text: type === "keydown" ? text : "",
            });
          break;
        }
      }
    }
  }

  helper.on(registry, TargetRegistry.Events.TargetCreated, (target) => {
    // Unowned windows would run invisibly with no Rune tab to close them.
    if (target.info().openerId || target._gBrowser.tabs.length > 1) {
      Services.tm.dispatchToMainThread(() => target.close());
      return;
    }
    const page = new Page(target);
    targets.set(target.id(), page);
    // Extensions can also open windows, which become tabs in Rune.
    let first = target._window.arguments?.[0];
    if (first instanceof Ci.nsIArray && first.length)
      first = first.queryElementAt(0, Ci.nsISupportsString);
    const url = first instanceof Ci.nsISupportsString ? first.data : "";
    if (url && url !== "about:blank") reserve(page, url);
  });
  helper.on(registry, TargetRegistry.Events.TargetDestroyed, (target) => {
    const page = targets.get(target.id());
    page?.unlistenDrag();
    page?.handler.dispose();
    if (page === current) current = null;
    if (page && !page.closed) page.send("RendererGone");
    targets.delete(target.id());
  });
  pipe.init({
    QueryInterface: ChromeUtils.generateQI([Ci.nsIRemoteDebuggingPipeClient]),
    disconnected() {
      pipe.stop();
      Services.startup.exitLastWindowClosingSurvivalArea();
      Services.startup.quit(Ci.nsIAppStartup.eForceQuit);
    },
    receiveMessage(message) {
      const [id, action] = JSON.parse(message);
      const [cmd, arg] =
        typeof action === "string" ? [action] : Object.entries(action)[0];
      if (cmd === "SiteData") {
        siteData?.receive(arg);
        return;
      }
      if (cmd === "Create") {
        const slot = {
          queue: ready
            .then(async () => {
              if (!native)
                Services.prefs.setCharPref(
                  "layout.css.devPixelsPerPx",
                  String(arg.size[2]),
                );
              await Promise.all([siteData?.seeded, extensions.ready]);
              const wanted = reserved.get(arg.url);
              reserved.delete(arg.url);
              const opening = wanted ? Promise.resolve(wanted) : spare;
              if (!wanted) spare = standby = null;
              // The spare may have closed while it waited.
              slot.page = await opening?.catch(() => null);
              if (!targets.has(slot.page?.target.id()))
                slot.page = await openWindow();
              await slot.page.open(id, arg.url, arg.size);
              tidy();
            })
            .catch((e) => {
              Cu.reportError(e);
              if (native)
                send(id, {
                  Failure:
                    "Firefox layer unavailable. Restart with BROWSER_PAGE_LAYER=0.",
                });
              send(id, "RendererGone");
            }),
        };
        tabs.set(id, slot);
        return;
      }
      if (cmd === "Extension" && !id) return extensions.receive(null, arg);
      const slot = tabs.get(id);
      if (!slot) return;
      if (["Move", "Button", "Wheel", "Key"].includes(cmd)) {
        lastInput = ChromeUtils.now();
        tidy();
      }
      if (cmd === "Ack") return slot.page?.target.screencastFrameAck();
      if (cmd === "Close") tabs.delete(id);
      // Collapse consecutive motions and resizes while Gecko is reflowing.
      // Never skip across a click, navigation or another input boundary.
      if (slot.pending?.cmd === cmd && (cmd === "Move" || cmd === "Resize")) {
        slot.pending.arg = arg;
        return;
      }
      const pending = { cmd, arg };
      slot.pending = pending;
      slot.queue = slot.queue
        .then(() => {
          if (slot.pending === pending) slot.pending = null;
          return slot.page?.command(cmd, pending.arg);
        })
        .catch((e) => {
          Cu.reportError(e);
          send(id, { Failure: "Firefox could not handle " + cmd });
        });
    },
  });
  send(0, native ? "Gecko/2-layer" : "Gecko/2-jpeg");
}
