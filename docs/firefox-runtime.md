# Firefox runtime

**Experimental · Apple silicon macOS · 27 December 2026**

Hold the plus button and choose **New Firefox tab**, or hold ⌘T in a Chromium
tab. To move a page, right-click its tab and choose **Open copy in Firefox**. Use `cargo run -- --temporary --firefox https://example.org`
to try a disposable profile. Chromium and Firefox tabs can show the same URL
and keep independent documents. They share cookies, local storage and
IndexedDB unless you turn that off.

A blue ring marks each Chromium tab and an orange flame each Firefox tab.

## How the prototype works

- Cargo runs [build_firefox.py](../scripts/build_firefox.py) on Apple silicon
  macOS. The [pin](../engines/firefox/runtime.json) identifies Playwright's
  desktop Firefox 159.0 build 1572 and the SHA-256 of its archive. The script
  verifies before unpacking, replaces the testing preferences and patches
  the Juggler startup module and frame bridge in a staged copy of `omni.ja`.
  Xcode's clang compiles the [AppKit bridge](../engines/firefox/layer.m)
  into the staged app. Changes to the pin, script, preferences, JavaScript
  or native bridge select a new cache directory. Removing
  the staged copy triggers restaging on the next build. Keep the checkout
  available at runtime. No system Firefox, Node or Playwright CLI is required.
- [Rust](../crates/browser/src/firefox.rs) starts one Firefox parent on demand
  per Browser window, using the profile's `firefox/` directory. Each live
  Gecko tab gets a Firefox window. The [parent bridge](../engines/firefox/host.js)
  accepts commands over an inherited socket pair on descriptors 3 and 4.
  It replaces the general automation dispatcher and opens no debug listener.
  One ordered queue per tab serializes input with navigation and resize.
- In a desktop session the staged app runs as a background agent. Firefox
  needs a realized Cocoa window for WebRender. The bridge prevents app
  activation and intercepts window ordering inside this helper to keep
  its windows transparent and mouse-inert. The parent deactivates hidden
  tabs via `docShellIsActive`. The runtime patch removes Juggler's forced
  active state so Firefox can honor those changes.
- The bridge locates the pinned version's `PixelHostingView` and moves
  WebRender's IOSurface-backed layer tree into a `CAContext` retained by the
  window. Rune receives the context ID and mounts a `CALayerHost` through
  [page_layer.m](../crates/browser/src/page_layer.m), shared with Chromium.
  The root uses top-left coordinates and offsets the page by its browser
  inset in points. Firefox updates its own tiles during input, repaint and
  resize. This path sends no page pixels through Rust.
- When native hosting is unavailable at launch, including headless Rust
  tests, Firefox streams JPEG frames to a Rust decoder. To force that path,
  set `BROWSER_PAGE_LAYER=0` before launch. This also affects Chromium.
  The startup handshake distinguishes both modes. A native attachment
  failure requires a restart to switch modes.
- Firefox owns the page and its docked desktop Toolbox. Use ⌘⌥I to toggle it,
  ⌘⌥J for Console and ⌘⇧C for the picker. The Toolbox shares the page layer.
  A stopped parent marks just its live tabs as crashed. Reload starts a new
  parent and loads the selected URL with its saved cookies and site storage.

## Shared site data

Each engine keeps its own store, so its pages stay synchronous and either
engine works alone. One [broker](../crates/browser/src/site_data.rs) per window
passes changes between them on its own thread. Chromium runs for the life of the
window, so its copy is the trusted one when Firefox starts or opens a site.

- **Cookies.** A [CEF patch](../engines/patches/cef/site-cookies.patch) exports
  Chromium's cookie change stream with partition keys. Firefox uses
  `Services.cookies` and its `cookie-changed` notification. Firefox's first
  navigation waits for the initial copy. Existing Firefox cookies are imported
  once. After that Chromium's copy wins at startup.
- **Local storage and IndexedDB.** Both engines run one
  [agent](../engines/site-data.js) that reads, compares and writes a site's
  data. In Chromium it runs in a hidden page on that origin. The host answers
  every request from that page itself, so none reaches the site or its service
  worker. In Firefox it runs in a sandbox with the site's principal.
  Firefox holds a document request until that site is copied, up to 5 seconds.
- **Finding changes.** Chromium reports them through `storage` events and
  DevTools IndexedDB tracking. Firefox reports local storage from each page
  process. It has no IndexedDB event, so the host checks the modification times
  of the site's database files every 400 ms while a page is open.
- **Conflicts.** An engine applies broker writes in order and acknowledges
  each one. A change it reports before that acknowledgement was already
  replaced by the pending write, so the broker drops it. Conflicts are settled
  per cookie, local storage key and IndexedDB record.
- **Stops.** A clean quit waits up to 2 seconds for Firefox's last writes. After
  a Firefox crash the next visit merges both copies, and Chromium wins
  conflicts. If Chromium restarts, it takes the current data from sites that are
  open in Firefox. `site-data.json` in the profile records which sites ended
  in sync. It holds origins but no site data.

Turn sharing off in **Settings**, or for one site in the page information
panel. Turning it back on merges the copies.

These stay separate:

- Session storage, Cache Storage, service workers and permissions.
- A whole IndexedDB database if it exceeds 16 MiB when encoded, or holds a value
  that cannot be copied, such as a `CryptoKey`.
- Third-party cookies without the `Partitioned` attribute, because Firefox
  partitions them all. Storage in cross-site frames stays separate too.
- `cf_clearance` and `__cf_bm`, which are tied to one browser.

Some sites tie a sign-in to a browser in other ways and still ask again in the
second engine. Chromium's device-bound sessions are off while sharing is on,
because a copied cookie would stop working. A site with a large database opens
more slowly in Firefox. An 8 MB test database added about two seconds.

Sharing also widens exposure. Once Firefox starts, a compromise of either
engine exposes the sign-ins of both, and Firefox's parent process here is
unsandboxed. Private windows share data only between their own two engines.

## Links and activation

Both engines cancel their own new windows and send Rune the address, so
`target="_blank"`, `window.open`, Command-click and middle-click open a tab
beside the page. Windows that a page opens without a click are blocked.

The new tab has no `window.opener`, and `window.open` returns `null`. Sign-in
popups that report back to their opener don't work yet. A form that posts to a
new tab loses its data.

Gecko makes itself a regular app when it shows its first window, then
activates. That gave Firefox a Dock icon and let it replace Browser's menu bar.
The AppKit bridge blocks both calls, and `focusmanager.testmode` lets page focus
work in a process that is never active. The system ignores the cursor of an
inactive app, so the bridge reads Gecko's choice and Rune shows it.

## Performance

`engine_performance` runs one page through both engines with the same input.
It takes about 90 seconds per round and needs an awake display.

```sh
ROUNDS=2 cargo test --locked -p browser engine_performance -- --ignored --nocapture
```

Medians of two rounds on an M-series MacBook at 120 Hz, 27 December 2026:

| | Chromium | Firefox |
| --- | --- | --- |
| Scrolling | 120 fps | 120 fps |
| Scroll lag seen by the page | 6 ms | 12 ms |
| Scroll lag seen by a page with 30 ms scripts | 25 ms | 171 ms |
| Mouse move, click and key to handler | 0.1–0.4 ms | 0.7–1.3 ms |
| Click to next frame | 0.9 ms | 6.2 ms |
| Next page | 26 ms | 32 ms |
| New tab | 45 ms | 123 ms |
| First launch of a profile, then later ones | 272, 258 ms | 1217, 896 ms |
| Memory with one tab after 13 s without input | 326 MiB | 630 MiB |
| Idle CPU | 1.4% | 0.2% |
| Script, DOM and canvas work | 807, 507, 23 ms | 1642, 640, 50 ms |

What keeps Firefox close:

- Mouse and wheel events go straight to the window. Juggler waits for the page
  to answer each one, which delayed later input by up to a second.
- One window stays open in reserve for the next tab. Opening one takes about
  135 ms.
- Each tab's window has its own renderer and keeps its textures while hidden.
  After ten seconds without input the parent asks Gecko to free them. In one
  test with four tabs that took Firefox from about 1030 to 730 MiB.
- Gecko's startup caches are cleared only when the staged build changes.

The rest is Gecko or this build. Stock Firefox 155 ran the script test in
1617 ms, so that gap is the engine's. It ran the DOM test in 369 ms, faster than
Chromium. Playwright's build has no profile-guided or link-time optimization,
and closing the DOM gap needs our own Gecko build.

Chromium's Energy Saver limits it to 30 fps on battery at 20% or less, and the
test turns that off. Gecko follows a 60 Hz timer if it starts while the display
sleeps, until it restarts.

## Verification and limits

```sh
cargo test --locked -p browser live_firefox -- --ignored --test-threads=1
cargo test --locked -p browser live_links -- --ignored --test-threads=1
cargo test --locked -p browser live_site_data -- --ignored --test-threads=1
```

The tests use loopback fixtures and temporary profiles. They exercise two
engines at one URL, high-DPI frames, mouse and keyboard input, wheel scrolling,
tab switching, Find, Console input, navigation, reopening, the Rune menu,
shared site data and parent restart. The native test launches desktop
Firefox explicitly. It checks WebGL 2 rendering, visibility changes, resize,
opening and closing the Toolbox, and reload with a single layer ID. It also
checks cursors, page focus and that Firefox stays a background process.

To check the actual pixels with existing screen capture access on macOS 14+
run the following command.

```sh
BROWSER_TEST_FIREFOX_PIXELS=1 cargo test --locked -p browser live_firefox_gpu_layer -- --ignored
```

The [test host](../crates/browser/tests/firefox_layer.m) calls the production
layer attachment function on a flipped AppKit view behind the desktop. It
samples only its own window through ScreenCaptureKit. The fixture draws a red
top strip and changes its WebGL canvas from blue to green on click. The test
checks orientation, the center and the lower right edge, including after
freeing textures, resize and reload. It saves no screenshots. Browser needs no capture access
for native rendering. The stock Firefox probe below is independent.

`CAContext` and `CALayerHost` are private Apple APIs. The view hierarchy and
the helper's window ordering hook depend on this Firefox build. Repeat the
pixel test when changing Gecko or macOS. Mixed-scale monitors and GPU
process restarts remain unverified.

Firefox currently restores the eligible URL and engine choice. Native history
stacks, scroll and drafts across restarts,
detached DevTools, permission prompts, certificate inspection, context menus,
full IME and accessibility still need work. Downloads are cancelled. The modified bundle is for development. There is
no release signing, update service or source build fallback for this pin.
macOS reports sandbox extension failures for plugin-container and GPU
helper service connection warnings in local tests. Firefox also logs missing DevToolsProcess actors during Toolbox
teardown. Verify sandbox enforcement and resolve these diagnostics before
shipping. The tests do not certify isolation against hostile content.

## Native layer research · 25 December 2026

The notes below predate the working desktop bridge. They cover stock
Firefox and alternative source builds. The current implementation uses the
pinned desktop runtime above and does not require a Gecko source checkout.

## Evidence levels

| Level | Claims |
| --- | --- |
| Ran here | Everything under [Probe results](#probe-results). |
| Read in source | Firefox 155.0.1 resources, upstream Gecko at [`5ddebe99`](https://github.com/mozilla-firefox/firefox/tree/5ddebe9946aa42ec527680071d0f8b16f335bbdf), this repository and the local projects below. |
| Reported by others | Behavior and measurements of the Thunderbolt experiment. We read parts of its source and did not build or run it. |

## Reusable work

| Source | Use | License |
| --- | --- | --- |
| [Thunderbolt PR 1724](https://github.com/thunderbird/thunderbolt/pull/1724) at `636412f5` | Best starting point. Out-of-process helper, `CAContext` export, input forwarding, prompts, cursors, bundling and sandbox checks. An open spike, not meant to merge. | MPL-2.0 |
| [Its Gecko branch](https://github.com/rdeprey/firefox/tree/e4fcd89a1c1738c6bb69f746c9fc37677971efbc) at `e4fcd89a` | Eight commits, 1,188 added lines in 38 files. Adds a macOS GeckoView target and embeds its widget in a host view. | Gecko's licenses, mostly MPL-2.0 |
| [GeckoView for iOS](https://github.com/mozilla-firefox/firefox/tree/5ddebe9946aa42ec527680071d0f8b16f335bbdf/mobile/ios) | In-tree model for the native bridge. Upstream calls it a prototype. | MPL-2.0 |
| `~/git/opencode-browse`, `rust/crates/browse-bidi` | Rust WebDriver BiDi client, about 4,400 lines with unit tests, plus live Firefox tests. Use for the test harness, not as the engine channel. | MIT |
| [Playwright's Firefox patches](https://github.com/microsoft/playwright/tree/d1e04e6a123802949452704adbae8126e7f86165/browser_patches/firefox) | Inherited-pipe debugging transport and a headless frame callback. Useful references for tests and a software fallback. | Repository Apache-2.0. The capture source carries an MPL-2.0 header. Check each file. |
| `~/git/donutbrowser` | Launches separate Firefox-family browsers with profiles. No embedding code. | AGPL-3.0. Do not copy into this project without a licensing decision. |
| `~/git/openbrowse`, `~/git/worldwidebrowser` | Nothing for Gecko. The first drives Chrome over CDP. The second is an uncommitted web app scaffold. | No license file found |
| `~/git/helium` | Chromium patches only. | GPL-3.0 |

## Fit with the current code

The macOS presentation seam already matches. The experiment's helper lifts
Gecko's root layer into a `CAContext` and sends its ID. Our
[protocol](../crates/protocol/src/lib.rs) has `Event::LayerContext(u32)` and
[page_layer.m](../crates/browser/src/page_layer.m) hosts that ID.

These parts need work first:

- **Engine identity.** The protocol has no engine, generation or `Hello`.
  [host.rs](../crates/browser/src/host.rs) sets up a CEF process and its error
  text assumes Chromium. Add the handshake and per-tab generation from the
  [architecture](architecture.md#one-interface-two-data-paths).
- **Input.** `Button` carries a position and pressed state. `Key` carries two
  integers. Gecko needs modifiers, button, click count, repeat, precise scroll
  phases and text composition.
- **Chromium-only commands.** `CreateLayer`, `Restore`, `BindDocument` and
  `UBlockReady` carry CEF or uBlock assumptions. Advertise capabilities and
  let Gecko omit them.
- **Copied frames.** The Mach receiver accepts only the direct host's PID. A
  frame sent by Gecko's GPU process would be rejected unless the parent
  forwards it. Layer hosting avoids this path.

## Runtime options

| Option | Rendering and input | DevTools and extensions | Verdict |
| --- | --- | --- | --- |
| A. Drive stock Firefox over BiDi | Screenshots, or a screencast written to a video file. Synthetic input. | Native ones exist inside Firefox's own window. | Test oracle only |
| B. GeckoView for macOS | Demonstrated by the Thunderbolt authors. | Server-side DevTools and a mobile subset of extension APIs. | Fastest first pixels |
| C. Desktop `browser/` build with the same widget patches | Same Cocoa backend, so the patches should mostly carry over. **Unproven.** | Keeps the desktop Toolbox and WebExtensions code. | Preferred product target |

Compare source builds B and C with the staged desktop bridge above.
The split is visible upstream:

- `browser/moz.configure` sets `MOZ_DEVTOOLS=all`. The toolkit default is
  `server`, and `devtools/moz.build` builds the client only for `all`.
- GeckoView registers five extra extension modules: `browserAction`,
  `browsingData`, `geckoViewAddons`, `pageAction` and `tabs`. Firefox 155 also
  ships `windows`, `menus`, `commands`, `sidebarAction`, `devtools`,
  `bookmarks`, `history`, `sessions` and others.

Option C has its own hard problem. Desktop extensions and the Toolbox expect
a `browser.xhtml` window with `gBrowser`. Rune would have to keep one hidden
native window per logical window, map tabs to it, and lift out only the page
area. Lifting the whole window would also show Firefox's toolbar.

## Integration details

### Rendering

- Gecko on macOS composites into Core Animation layers. Its
  [GPU process work](https://bugzilla.mozilla.org/show_bug.cgi?id=1889757) is
  resolved for Firefox 143. GPU-side surfaces go to the parent, which commits
  them to the real layer tree
  ([source](https://github.com/mozilla-firefox/firefox/blob/5ddebe9946aa42ec527680071d0f8b16f335bbdf/gfx/layers/NativeLayerRootRemoteMacParent.mm)).
  The host can therefore export one context from the parent process.
- [Bug 2060349](https://bugzilla.mozilla.org/show_bug.cgi?id=2060349)
  generalized that protocol beyond macOS in Firefox 155, and Wayland
  implementations are in the tree. This is a lead for Linux, not a working
  export path. We found no equivalent Windows embedding example.
- The helper sets `MOZ_WINDOW_OCCLUSION=0` because its carrier window is
  offscreen. Background tabs then need explicit visibility control or they
  will keep painting.
- `CAContext` and `CALayerHost` are private Apple interfaces. Rune already
  accepts that risk for Chromium.
- A context ID does not identify a document. The architecture's requirement
  to tie a frame to a committed document remains unsolved here.

### Input, accessibility and IME

The helper rebuilds mouse, scroll and key events as `NSEvent`s for its carrier
window. We found no marked-text or `NSTextInputClient` forwarding in the files
we read, and its session settings turn the full accessibility tree off. Treat
IME, candidate placement, VoiceOver and drag and drop as unproven. The authors
also list missing `keydown` events for shortcuts that the host menu handles.

### DevTools

Firefox ships a Toolbox that binds to a tab, and two can be open at once on
identical URLs (tested below). Give the Toolbox document its own layer and
input route, like the Chromium inspector. A direct in-process connection
avoids a listener. The stock Remote Agent is a TCP WebSocket
[restricted to loopback](https://firefox-source-docs.mozilla.org/remote/Security.html),
which conflicts with our rule against listening debug ports.

### Extensions

Unmodified Firefox runs MV2 blocking `webRequest` and MV3 messaging (tested
below). Release Firefox requires
[signed add-ons](https://extensionworkshop.com/documentation/publish/signing-and-distribution-overview/)
for permanent installation, so the staged build turns that check off. Rune owns
the buttons, prompts and list, and [shares them with Chromium](extensions.md#shared-extensions).
Every tab has its own Gecko window. The host presents the visible one as the
front window and hides those that it keeps in reserve.

### Profiles and process isolation

Use one Gecko host per browser profile, with an app-owned Gecko profile
directory. User contexts partition storage inside one profile, but they share
extensions and preferences, so they do not replace separate profiles. The
experiment reports sandboxed content and GPU processes, with an **unsandboxed
parent helper**. Repeat that check on our own build.

## Probe results

[probe_firefox.py](../scripts/probe_firefox.py) needs Python 3.9 and no
packages. It creates a temporary home and profile, starts Firefox headless,
serves pages on loopback, sends other proxied traffic to a dead port and
removes its temporary files at exit. A 60-second watchdog stops a stuck browser.
The probe uses a temporary loopback WebDriver BiDi port with
`--remote-allow-system-access` so the test can open the Firefox Toolbox.
Keep this flag out of the browser host and regular profiles.

```sh
python3 -B scripts/probe_firefox.py
```

Firefox 155.0.1 (build 20260903215306) passed all 12 checks in three
consecutive runs. A modified copy with blocking disabled and both Toolboxes
aimed at one tab failed exactly those two checks.

| Verified | Observation |
| --- | --- |
| Independent tabs | Two tabs at one URL had different document IDs and made one request each. |
| Input | Clicks and typing were trusted events, reached only the target tab and changed its pixels. |
| Size and scale | 640 × 400 at 2x produced a 1280 × 800 image. The document survived. |
| DevTools | Two Toolboxes stayed open, and each console read its own tab's document ID. |
| Storage | Cookies and local storage were hidden from a second user context. |
| MV2 | A blocking `webRequest` listener stopped requests before the server saw them, in both tabs. |
| MV3 | Content scripts messaged a background script and received distinct tab IDs. |
| Shutdown | Firefox exited with status 0. |

Median screenshot time at 1280 × 800 was 15 to 24 ms per run. That is around
or above a 60 Hz frame budget before decoding, on a trivial page. Firefox 155's
`browsingContext.startScreencast` appends encoded video to a file in 10-second
slices. Neither can present a live tab.

**Not covered:** embedding, `CAContext` export, GPU rendering, foreground
focus, IME, accessibility, sandbox enforcement, signed add-ons, private
windows, crash recovery, Linux and Windows. Firefox also logged repeated
`sandbox_extension_issue_file_to_process` errors in the temporary home. Pages
worked, and we did not trace the cause.

## Licensing and distribution

This is an engineering summary, not legal advice.

- **MPL-2.0** applies per file. We can ship Gecko beside our own code, but must
  offer the source of the MPL files we distribute, including our changes.
  New files with no MPL code can use another license.
  See [Mozilla's FAQ](https://www.mozilla.org/en-US/MPL/2.0/FAQ/). Keep copied
  helper code in separate files with its headers.
- **Third-party notices.** Gecko bundles code under other licenses. Ship the
  notices from `toolkit/content/license.html`.
- **Trademarks.** Mozilla's
  [distribution policy](https://www.mozilla.org/en-US/about/partnerships/distribution/)
  covers unaltered copies only. A patched build needs its own name and icons
  unless Mozilla agrees otherwise. Label the engine "Gecko" until that is settled.
- **Do not repackage Firefox.app.** It is signed by Mozilla and lacks the entry
  points. Its resources were read for this report and nothing was copied.
- **This repository has no license file.** Choose one before importing code.

## Cost

The Thunderbolt authors report the figures below on an M5 Pro, for an
in-process GeckoView build without PGO or LTO. They predate the move to a
helper process.

| Measure | Reported |
| --- | --- |
| Full source build | 23 minutes |
| Stripped Apple silicon runtime | 276 MiB, about 68 MiB compressed |
| Extra memory over WKWebView | 157 MiB on a small page, 382 MiB on a Wikipedia article |

Patch maintenance is the larger cost. The branch was already 5,621 commits
behind upstream when checked, three weeks after its base. Security releases
must be rebased, built, tested and signed quickly, or the engine should be
withdrawn as the [architecture](architecture.md#publishing-and-maintenance) requires.

## Further work for a source-built port

1. **Prepare the protocol.** Extend the per-tab engine choice with generations,
   capabilities and full input events. Prove them with the Chromium host. No Gecko needed.
2. **Reproduce the experiment.** Pin the Gecko revision above and use a
   build volume with room for a source checkout and build artifacts. Confirm its layer appears
   in a Rune page slot beside a Chromium tab. *Pass:* resize, click, type and
   close one tab while the other keeps its document.
3. **Decide between B and C.** Apply the widget patches to a `browser/` build.
   Show one page area without Firefox's toolbar, open its Toolbox in a second
   layer and run the probe's extension checks. *Stop* if hidden browser windows
   cannot track Rune's tabs, then reconsider the extension requirement or defer
   Gecko.
4. **Test the risky input paths.** Japanese IME, VoiceOver, drag and drop,
   popups, `<select>`, fullscreen and a display scale change.
5. **Verify isolation.** Check every child's sandbox, decide how to restrict the
   parent, and confirm that no debug port is listening.
6. **Rehearse an update.** Rebase onto the next Firefox release and record the
   time and conflicts. Use the result to decide whether to ship.

Ask Mozilla whether a macOS embedding target could go upstream. That would
remove most of the maintenance cost. Treat Linux and Windows as separate ports.
