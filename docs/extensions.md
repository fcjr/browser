# Desktop extension compatibility

**Release target** · Run unmodified Chrome extensions on Chromium and Firefox
WebExtensions on Gecko. Support Manifest V2 and V3 in both. Track each
combination separately on macOS, Linux and Windows. A package that loads
but loses its toolbar, background events or request filtering fails.

## What works today

| Runtime | Evidence | Remaining work |
| --- | --- | --- |
| Chromium MV3 | The [local test](../crates/browser/src/extensions.rs) loads an unpacked extension on Apple silicon with both stock and patched CEF 158. It exercises two tabs, content scripts, distinct native tab IDs, worker messaging, local storage and a static request block. | Native browser services, Rune extension UI, packaged installs, durable state, updates and the full API suite. |
| Chromium MV2 | On Apple silicon the [patched runtime](../engines/patches/chromium/mv2-opt-in.patch) runs the [unpacked MV2 fixture](../crates/browser/tests/extensions/chromium-mv2) in two tabs. It checks content scripts, distinct tab IDs, persistent background messaging, local storage and blocking webRequest on both tabs. Stock builds reject MV2. The separate [uBlock Origin test](#ublock-origin) exercises a real MV2 blocker. | Validate additional extensions, event pages, packaged installs, persistent state and the remaining API suite on all three platforms. |
| Firefox MV2 and MV3 | On Apple silicon the [shared test](../crates/browser/src/extensions.rs) adds one package made for each browser to both engines while they run. It checks content scripts, badges, blocking webRequest, popups, `tabs.create`, options pages, turning off, restart and removal. | Sidebars, commands, notifications, contextual identities and the remaining API suite. |

See the [development instructions](../README.md#extension-development).
Signature verification and automatic updates are separate release gates.

## Shared extensions

Rune owns one list of extensions per profile, in `extensions/list.json`.
[Adding a package](../crates/browser/src/extensions/package.rs) writes a copy
for each engine.

- Chromium gets an unpacked folder. A `key` in its manifest keeps the ID that
  the store uses, so the extension's own checks still work.
- Firefox gets an XPI. An add-on from Mozilla that already has an ID stays
  byte for byte the same. Others get an ID, and a background page in place
  of a Chromium service worker.

[The store](../crates/browser/src/extensions/store.rs) downloads from the
two stores over HTTPS. It checks Mozilla's published hash and the ID inside
a Chrome package. It does not verify CRX or XPI signatures. The Firefox
build accepts unsigned add-ons because converted ones cannot be signed.
Gecko can install only what Rune asks it to: `xpinstall.enabled` and
`extensions.webapi.enabled` are off.

Both engines report the same [events](../crates/protocol/src/lib.rs) for
buttons, popups, prompts and new tabs.

- In Chromium the [window patch](../engines/patches/cef/extension-window.patch)
  presents every page as one browser window. Rune draws the popup page.
- In Firefox [extensions.js](../engines/firefox/extensions.js) drives
  `AddonManager` and draws the popup over the page. A panel would be a
  native window that Rune cannot place.

Store buttons lead to Rune's dialog. Firefox reports a clicked add-on link
that it refuses to install. In Chromium a [script](../crates/chromium/src/store.js)
on the Chrome Web Store's own origin replaces the call that would open
Chrome's dialog. Rune then uses the address of the visible tab, never one
that the page supplies.

## uBlock Origin

[Build-time verification](../scripts/ublock.py) checks the upstream Chromium
ZIP and Firefox XPI against the [release pin](../engines/ublock.json). The Rune executable
embeds those bytes. The [loader](../crates/browser/src/extensions.rs)
refreshes the unpacked code at a stable path in the locked profile and
derives the same keyless extension ID as Chromium. Settings live separately
in Chromium's extension storage. The unmodified extension has access to all
sites in its profile and starts by default. `--no-ublock` opts out for one run.
Firefox installs its XPI before the first page loads. The steps below cover Chromium.

1. Use the profile's primary Chromium context so pages and uBlock share a
   context. Enable the profile's developer mode preference through CEF.
   Chromium checks it when uBlock reloads itself on first install.
2. The [host](../crates/chromium/src/ublock.rs) starts each web tab on
   uBlock's own empty document. It waits for the background page's
   `readyToFilter` and `supportStats.allReadyAfter` signals. In the pinned
   [startup code](https://github.com/gorhill/uBlock/blob/1.78.0/src/js/start.js)
   the second signal follows network listener setup. The host retries if
   installation invalidates the document. After 30 seconds it reports an
   error and keeps the tab from navigating. Recheck both signals on upgrades.
3. On that document, `chrome.tabs.getCurrent` supplies the native tab ID.
   Rune opens the upstream popup in its own surface with that ID. The site
   switch applies to the site across tabs. A separate button opens the
   dashboard in a regular tab.
4. Cosmetic filters use `tabs.insertCSS`. Chromium normally expects a
   window controller there. The [Alloy patch](../engines/patches/chromium/alloy-script-executor.patch)
   accepts a primary CEF-owned tab after the existing profile, permission
   and frame checks. Guest and prerender contents remain excluded.

On Apple silicon, `cargo ublock --test` checks two simultaneous cold tabs,
distinct Chromium IDs, a control script, a blocked script, the computed
style of an ad element, popup targeting and dashboard navigation. The
[fixture](../crates/browser/src/extensions.rs) uses rules from the bundled
filter lists. A restart test toggles the site switch, reopens the same
profile and checks cookies, web storage, bookmarks and filtering. It also
checks another profile and a single-launch opt-out. Retest the rules when
updating the archive. Full extension window management, additional popup
tools and other OS targets still need validation.

## Native execution and per-tab access

- Use Chromium's extension service, renderer bindings, isolated worlds,
  extension origins, network hooks and process manager. Test CEF windowless
  tabs against native tab and window APIs early. If Alloy lacks a browser
  service, integrate it in the pinned CEF/Chromium source or use a Chromium
  browser host that retains the service and exposes its surface to Rune.
- Keep Firefox's desktop WebExtensions parent and child modules, add-on
  database, permission manager, channel hooks, extension processes and
  browser window integration. Exercise Firefox-specific features including
  contextual identities, sidebars, promise-based messaging and response
  filtering. Preserve the native background lifecycle for each version.
  [MDN documents how background contexts differ across browsers](https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/manifest.json/background).
- Install once per browser profile and ecosystem. One instance of each
  native extension runtime serves all matching tabs in that profile.
  Background work follows the native lifecycle even with zero open tabs.
  Preserve separate extension IDs, storage, consent and update channels
  when a publisher distributes versions for both stores.
- The session owner maps each logical tab and generation to a native host,
  window, tab, frame and document. Resolve every extension API target against
  this map and the engine's permission checks. Preserve relative tab order
  among visible tabs. A hidden or foreign tab must never become the target
  of a command intended for the active tab. Report no accessible active tab
  when another engine owns it.
- During a switch, evaluate destination access before dispatch. Warn when
  a previously active blocker, password manager or other extension cannot
  run on the chosen engine. A canceled switch keeps the original bindings.
  On commit, retire the old native tab, revoke temporary grants and close
  its ports and popups. Activate the new binding and ignore stale callbacks.
  Keep cross-engine traffic, content, cookies and privileged URLs private.
  Installing an extension never changes routing rules.
- WebKit and Servo have no inherited access to either extension runtime.
  Offer an explicit compatible engine choice. A future compatibility layer
  must pass the same suites before claiming support on another engine.

## Installation, updates and permissions

Rune provides **Extensions**, a pinnable action area and a manager showing
publisher, source, version, manifest, engine, permissions and current-site
access. Support install, enable, disable, remove, repair, pin, shortcuts,
site controls, private-window opt-in, update and developer reload. Show the
engine's actual state and last error. A startup argument alone cannot confirm
successful installation.

1. Support the Chrome Web Store and Firefox Add-ons where distribution is
   available, signed CRX3 and XPI files, and explicit developer loading of
   unpacked directories. Surface unavailable sources and unsupported versions
   before requesting consent. Never silently convert, re-sign or substitute
   a package. Follow [Firefox's signing and distribution model](https://extensionworkshop.com/documentation/publish/signing-and-distribution-overview/).
2. In the native host, validate package bounds, paths, signature chain,
   identity, manifest, version compatibility, policy and blocklist before
   activation. Bind each update to the original identity and approved source.
   Stage updates atomically. Retain the last allowed version on failure.
   Disable revoked packages. Pause for consent on broader privileges.
3. Show trusted Rune prompts for required permissions and host patterns.
   Enforce optional grants, withheld access, user gestures, temporary
   `activeTab`, file access and private contexts in the engine. Follow
   native private-mode separation. Do not grant extensions access to Rune
   internals, the session pipe or arbitrary native programs. Native messaging
   uses registered hosts with explicit extension allowlists.
4. Preserve signed packages and settings across ordinary restarts.
   Rebuild Rune from a snapshot of actions, badges, grants and open views
   after HMR. Do not reinstall, duplicate listeners, wake a suspended worker
   unnecessarily or rerun page scripts. Restart only the affected engine
   after native patch changes. Recheck permissions on host reconnection.

## Rune and the host protocol

Use a versioned control channel separate from frame transport. The host
advertises its engine build, manifest versions, API set, package formats and
UI capabilities. Identify a runtime by profile, engine and private context.
Scope requests by extension ID, instance generation and request ID. Include
the tab and document generation for page-bound actions.

| Direction | Operations |
| --- | --- |
| Rune to host | Inspect package, accept or cancel a pending install, enable, disable, update, uninstall, change a grant, invoke an action, attach a view or debugger. |
| Host to Rune | Registry snapshots and sequenced deltas, install result, prompt, access state, action icon/title/badge changes, menu models, view lifecycle, worker and background debug targets. |
| Extension to browser | Route tabs, windows, commands, context menus, sidebar, downloads, bookmarks, history and related browser APIs through native permission checks and a scoped session service. Return native results and events. |

Render popup documents, options, sidebars and DevTools panels in the
owning engine with their native extension principal. Rune owns placement,
focus, dismissal, keyboard traversal and prompt chrome. Keep synchronous
blocking decisions and request rules in the native network path. A slow UI
or a disconnected inspector must never silently disable filtering.

## Maintaining Manifest V2

[Chrome's retirement timeline](https://developer.chrome.com/docs/extensions/develop/migrate/mv2-deprecation-timeline)
rules out relying on Chrome or its store to deliver MV2. Support local
developer fixtures and independently distributed verified packages.
[Mozilla describes continued support for both manifests](https://blog.mozilla.org/en/firefox/firefox-manifest-v3-adblockers/).
Verify the exact Firefox pin and required APIs on every upgrade.

Helium revision `033c8acf26789fec4443503d93c0831876b34a7e` targets Chromium
159. Its [MV2 patch](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/patches/ungoogled-chromium/extensions-manifestv2.patch)
changes the legacy disable decision and deprecation UI. Its store delivery
patches are separate. Our Chromium 158 pin still parses version 2 in
[extension.cc](https://chromium.googlesource.com/chromium/src/+/5ff9b21a37fbc784561076fb23670ae4694bb605/extensions/common/extension.cc).
The [native handler](https://chromium.googlesource.com/chromium/src/+/5ff9b21a37fbc784561076fb23670ae4694bb605/extensions/browser/manifest_v2_handler.cc)
consults a shared eligibility predicate for installation and enablement.

The [Chromium patch](../engines/patches/chromium/mv2-opt-in.patch) changes that predicate only for ordinary MV2 extensions
with `--browser-enable-mv2`. It leaves package verification, permission
checks and other manifest types alone. The [engine recipe](../engines/chromium.json) keeps this change in a
separate series for `cargo mv2`. The [builder](../scripts/build_cef.py)
applies it from the pinned Chromium source root after CEF patches. Include the
patch bytes, upstream revisions and compatibility tests in the custom
recipe. Never label the stock prebuilt as MV2-capable. On each rebase,
check the parser, background pages, blocking hooks and API availability
independently. Restore removed implementation where needed or mark the
combination unsupported. Keep taking security updates.

### First navigation on a fresh profile

Two CEF changes handle the interval between loading an extension and its
first chance to filter a request.

1. An [extension background page](../engines/patches/cef/extension-background-page.patch)
   belongs to Chromium's extension host. Classify its frame as external to
   CEF's visible browsers immediately. Otherwise its renderer waits for a
   window association that never arrives.
2. The [startup patch](../engines/patches/cef/extension-startup.patch) holds
   CEF's context-ready callback while Chromium initializes explicitly loaded
   extensions. Check registry readiness, initial content scripts, persistent
   background pages and enabled static rule sets on the UI thread. Keep the
   event loop responsive. If startup takes over ten seconds, quit the host
   before sending the first navigation. Do not start a lazy background page
   or worker just to confirm readiness.

The Rust host starts reading the command pipe from that callback. The
[local fixture](../crates/browser/src/extensions.rs) submits a navigation
immediately after spawning the process. The server must receive one allowed
request per tab and zero blocked requests, including on the first tab.
This covers the synchronous registration used by the fixture. An extension
that delays adding its own listeners can still miss early events.

## What qualifies as full support

Compare behavior against the pinned upstream desktop browser and its
extension test suites. For retired Chromium MV2 behavior use a frozen
reference suite and recorded expectations on local fixtures. Publish
results by OS, build ID, ecosystem, manifest and API. Track missing or
vendor-restricted services explicitly. A required gap blocks a full
compatibility claim.

| Gate | Required evidence |
| --- | --- |
| Packages and identity | Install from each supported store and signed local package. Test invalid signature, tampering, revocation, update, rollback, permission growth, removal, reload and restart. |
| Execution | Exercise content scripts at each injection phase, cross-origin frames, programmatic injection, messaging, ports, storage, alarms, MV2 persistent and event pages, MV3 worker suspension and wake, Firefox background scripts and module loading. |
| Filtering | Run an unmodified full MV2 blocker and an MV3 rules-based blocker. Check canceled requests at the server, redirects, headers, exceptions, dynamic and session rules, navigation, worker restart and a disconnected Rune UI. |
| Browser integration | Test tab/window events, action popups and badges, shortcuts, context menus, options, sidebars, cookies, privacy, proxy, downloads, history, bookmarks, clipboard, notifications, identity flows, native messaging and DevTools extensions. Compare the remaining public API inventory automatically. |
| Isolation and HMR | Use identical URLs across profiles, private sessions and engines. Deny unauthorized access, exercise granted and revoked hosts, switch during a prompt, hot-reload Rune and crash one host. Assert no duplicate event, replayed form, stale grant or leaked tab. |
| Real packages | Pin representative unmodified signed blockers, password managers, developer tools and a Firefox container extension. Test with disposable accounts and mock native hosts. Record package hashes and observed results. |
