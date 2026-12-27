# A Rune browser with interchangeable engines

Design proposal for a standalone Rust workspace · December 2026

See the [current implementation](../README.md) and [Widevine investigation](widevine.md).
The following sections describe the intended design, including future commands.

**Each tab chooses its own engine and outlives the UI that displays it.**
Two tabs can show the same URL through different engines in one Rune window,
each with its own full DevTools session. Run the Rune window, the browser
session and each engine in separate processes. During development, replacing
the address bar or rebuilding the entire window must leave a half-filled form,
a playing video and a live WebSocket alone. A user switching engines explicitly
gets a new page load in the same logical tab.

Target macOS, Linux and Windows from the first working build. Start with
Chromium via CEF as the default, then add Servo to prove the interface works
across engines. Develop WebKit and Gecko as separate ports. The first milestone
is one real browser on all three systems. Four selectable engines on each
system is the longer-term target.

## What developers type

These are proposed commands for the new repository. Plain `cargo build` builds
both executables. Launch `target/debug/browser` (`browser.exe` on Windows) or
use the development loop. The other commands are workspace aliases for a
small Rust task runner.

```sh
cargo build                                  # default engine, verified cache or source
cargo dev                                    # watch chrome, adapters and patches
cargo dev --engines chromium,servo            # two engines available in one session
cargo engine build chromium --source         # force the pinned source recipe
cargo engine doctor chromium                 # check prerequisites and explain cache misses
cargo engine update chromium --to <revision> # prepare a reviewable pin and patch change
cargo bundle --release --engines chromium,servo
```

Set `BROWSER_ENGINES=chromium,servo` in the build environment to change the
available engines. The task runner translates `--engines` into the same setting.
The list determines what ships. The session owner selects an engine per tab.
The default development build includes everything required to launch locally.
An engine selector lists only installed, compatible engines and explains missing
capabilities. No downloads on tab creation. A release bundle carries the chosen
engines and runs without the checkout, Cargo, or a network connection to the
artifact service.

## Per-tab engine selection

Put an engine picker in the Rune address bar and the context menu of each
tab. Offer **Auto**, **Chromium**, **WebKit**, **Servo** and **Gecko** when
available. Show the running engine and why it was selected, for example
“Servo · This tab” or “WebKit · Site rule”. Right-clicking a background tab
targets that tab even if focus changes while the menu is open.

| Tab in one window | Tab setting | Running engine | Reason |
| --- | --- | --- | --- |
| 1 · docs.example.org | Auto | WebKit | Saved rule for docs.example.org |
| 2 · docs.example.org | Servo | Servo | Explicit choice for tab 2 |
| 3 · mail.example.org | Auto | Chromium | Profile default |

The session owner stores three distinct values per stable `TabId`.

- **Preference** is `Auto` or `Pinned(EngineId)`. A pin follows the tab across
  sites, window moves, UI reloads and session restore. It never edits a site
  rule. **Always use this engine for this site** is a separate action.
- **Active page** records the host, engine, generation and selection reason
  of the committed page, or is empty for a new tab.
- **Pending switch** holds a request ID, candidate generation, target engine
  and proposed preference until the replacement succeeds.

### Decision order

Resolve the destination before sending its first request. For an independent
top-level navigation, use the tab pin first, then an exact hostname rule
in Auto mode, then the profile default (initially Chromium). Parse the URL
and compare normalized hostnames. Never match on text in the path or query.
If the selected engine is missing or incompatible, keep the current page
and offer an explicit alternative. Never send the URL to a fallback silently.

| Action | Decision |
| --- | --- |
| New blank tab, external URL or independently opened link | Start in Auto. Defer engine creation until there is a destination. **Open in another engine** creates a new pinned tab. |
| Address entry, bookmark or eligible top-level link | Resolve once before dispatch. For a link already owned by an engine, require a cancellable pre-request event and safe GET semantics to reroute. Otherwise keep the current engine. |
| Redirect, form submission, script navigation, subframe or subresource | Stay in the initiating page's engine. A popup requiring a live opener stays with that engine while the relationship is required. |
| Reload, back, forward, tab focus, window move or UI reconnect | Reuse the current binding. Never reevaluate rules just because a tab became visible. |
| Change a tab's picker | Resolve against its current eligible URL. If the engine matches, update the preference without a reload. Otherwise use the switch procedure below. |
| Edit a site rule or profile default | Apply on the next eligible navigation. Leave open documents alone. |

Persist the preference and last committed engine for ordinary tabs. A cold
restore reopens eligible pages with their recorded engine, preserving Auto
for future decisions. Private tabs leave no persisted choice. Two tabs may
share an engine host while retaining independent page identities and choices.

## Process ownership

```text
browser                                      stable Rust session owner
  ├── browser-ui                             Rune window and page surfaces
  ├── engine-chromium / personal             CEF browser process
  │     └── Chromium renderers, GPU, network and other helpers
  ├── engine-servo / personal                Servo embedder and its children
  └── engine-chromium / private-42            separate ephemeral context

UI ── user intents ──► browser ── commands ──► engine
UI ◄── tab snapshots ─ browser ◄── events ─── engine
UI ◄════════════ leased frame buffers ═══════ engine
```

- **Rune** owns windows, tabs as displayed, the omnibox, menus, permission
  prompts, focus, accessibility for chrome and compositing. Its view code
  receives an immutable snapshot and dispatches typed actions. Mounting a
  page slot attaches a consumer to a live page. Unmounting detaches it.
- **The session owner** owns tab IDs, ordering, engine selection, profiles,
  navigation policy, permissions, engine lifetimes and UI reconnection.
  Persist session metadata for cold start. Keep private sessions and transient
  editing state in memory. In development, a UI disconnect never means Quit.
- **An engine host** owns the actual browsing contexts, including JavaScript,
  DOM, network stack, storage, page history and upstream subprocesses. Start
  one host lazily per engine and profile partition. Tabs can share a host.
  Keep engine libraries and their event loops out of the Rune process.
- **The runtime package** contains the host executable, upstream libraries,
  helpers, matching DevTools frontend and backend, resources, licenses and
  a manifest. The manifest advertises the
  engine, port, build ID, target, protocol range and capabilities. Select a
  package at runtime without relinking Rune.

A host crash affects the tabs in its partition. Show recovery UI there and
keep other hosts running. Require an explicit user action to retry after
repeated crashes. Preserve upstream renderer sandboxing and process isolation.
A process boundary alone is insufficient for arbitrary websites. Gate public
browsing per port on verified sandbox, origin, TLS and permission behavior.
See [Chromium's sandbox design](https://chromium.googlesource.com/chromium/src/+/main/docs/design/sandbox.md).

### Current Chromium recovery path

The [Rune process](../crates/browser/src/main.rs) owns the session today.
It holds the profile lock through host teardown and the last session write.
The [snapshot](../crates/browser/src/session.rs) records a format version,
clean-exit flag, placement, current tabs and a separate set awaiting recovery.
The app marks the session dirty before the first page loads. Tab changes,
main-frame address events and placement changes update the latest snapshot.
A worker coalesces writes over 200 ms and replaces the file atomically from
the same directory. Both shutdown hooks flush the final state.

On an interrupted launch the old pages stay dormant until the user accepts
recovery. Further interruptions preserve unresolved tabs and new work. The
selected restored page receives a new Chromium view through the usual uBlock
startup path. Other tabs allocate a page only on first selection. Renderer
termination and host disconnection expose separate manual retry actions.
Cold starts regenerate tab IDs. Only Chromium is implemented, so the current
format has no engine override.

Version 2 of the snapshot reads version 1 URL lists as one entry per tab.
Chromium supplies the main-frame navigation index, entry count and POST
flag on commit. The UI mirrors traversal, replacement and branch pruning.
Root scroll events update just the active entry of the affected tab without
rebuilding the toolbar. Offsets are saved in CSS pixels. The first restored
page waits for layout so the host can convert to the target display scale.

The [CEF patch](../engines/patches/cef/session-history.patch) consumes the
saved stack in the browser process before handing creation metadata to
renderers. It waits for the requested URL after the uBlock readiness page,
which must finish loading first because a pending navigation blocks the restore,
builds fresh Blink page states from eligible URLs and offsets and uses
`NavigationController::Restore` to populate native history. The selected
entry loads first. Other entries make no requests until traversal. Each
tab is limited to Chromium’s 50 entries and a URL budget of 112 KiB within
the 128 KiB IPC message. Browser excludes POST entries, credentials and
internal URLs. It never serializes raw Blink state or request bodies.

Each version 2 entry has an optional [document record](../crates/protocol/src/document.rs).
Browser strips these records from the native history command. After an
eligible main-frame commit it sends only that entry’s record to the
[Chromium host](../crates/chromium/src/document.rs). A per-tab sequence
and the committed URL guard both directions of this exchange. A new
navigation after Back discards the replaced branch, even for a repeated URL.

The host keeps a single record per selected entry. It binds each child
separately after checking its ancestor chain of committed URLs, frame
names and sibling indices. A child receives only its own controls and
offsets. Its renderer checks the origin captured when the V8 context was
created. Child tokens expire on navigation or detach. This also supports
`about:blank` and `about:srcdoc` documents that inherit the enclosing
origin. Opaque origins are excluded. A child navigation can move Chromium’s
history cursor without changing the main address. On reload, the session
owner moves the existing page record to the new index.

The [renderer listener](../crates/chromium/src/document.js) receives data
as V8 arguments. It tracks trusted edits to standard form controls and
scroll events on nested elements. It matches IDs or exact paths beneath a
stable ancestor, checking the tag, name, type and form before applying a
value. Restoration retries unresolved targets for a few seconds as the
page builds its layout. User interaction stops pending pane moves. A
normal reset or submission clears the affected form’s edits. Restoration
does not dispatch input events or submit forms.

For `contenteditable` and `designMode` documents the renderer records the
text fingerprint before the first edit. It skips changed, nonempty editors
on restore. After trusted input it walks at most 2,048 nodes to a depth of
32. It reconstructs text, an allowlist of formatting elements, a few style
flags and HTTP(S) links using DOM methods. It never parses arbitrary saved
HTML. Remote images use HTTP(S) URLs and omit the referrer. Inline and
blob images use a separate raster image bundle.

The record holds at most 32 child frames up to eight levels deep, 64
controls and 64 panes, 32 KiB per value and 48 KiB total including JSON
escaping. When the budget fills, the host drops the least recently updated
child records first. Updates replace only the corresponding
entry in the writer’s snapshot. Drafts have the same plain-text storage as
URLs. Sensitive field filtering is best effort. Temporary sessions skip the
listener. The windowless `live_document_recovery` test checks actual DOM
values after clean startup and after recovery and history traversal.
`live_embedded_recovery` covers editors, nested and cross-origin frames,
duplicate URLs, opaque origins, frame replacement and unsafe links.

### Editor models and draft files

[Editor adapters](../crates/chromium/src/document/editors.js) capture
Quill deltas, Lexical editor state and Tiptap’s ProseMirror document and
selection. The page must expose a recognizable instance on the editable
element or through Quill’s lookup API. A custom editor can supply a
versioned, synchronous adapter on its contenteditable root.

```js
element.browserSession = {
    version: "1",
    capture: () => editor.getDocumentJSON(),
    restore: data => editor.replaceDocument(data)
}
```

Use a small JSON document. The renderer checks the adapter ID and rejects
unsupported values and unsafe markup before handing data to a model.
A missing or incompatible adapter falls back to the formatted DOM where
possible. JavaScript closures, plugin objects and undo stacks are outside
the snapshot. No editor adapter runs in the browser process.

[Media capture](../crates/chromium/src/document/media.js) reads selected
files and PNG, JPEG, GIF, WebP, BMP or AVIF images. Each file selection or
editor image bundle travels over CEF IPC to a bounded [storage worker](../crates/chromium/src/document/assets.rs).
The worker writes private, randomly named files in `session-assets` alongside
`session.json`. Encoded bundles are limited to 12 MiB each and 128 MiB per
profile. Only the opaque reference and display label enter the session
record. A renderer can retain a reference already bound to its field or
consume one issued to its current frame. A page-supplied filename never
selects a local file.

The host validates the entry, frame token and asset again on delivery.
Attachment contents require a Rune toolbar decision. Browser restores
approved files as in-memory File objects without exposing a local path.
Discard clears the reference even if the renderer stops responding. After
each successful checkpoint the writer removes copies dropped from the
current session and pending recovery. Startup also clears orphaned copies.

On macOS, run the isolated file and image tests with the following commands.
The optional bundle also exercises the real editor packages. These npm
dependencies are used only to build the test fixture.

```sh
cargo build --locked -p browser --example latency_host
mkdir -p deps/mv2/editor-test
cp scripts/fixtures/editors.js deps/mv2/editor-test/fixture.js
(
  cd deps/mv2/editor-test
  npm install --ignore-scripts --no-audit --no-fund esbuild@0.25.5 quill@2.0.3 \
    lexical@0.28.0 @lexical/plain-text@0.28.0 @tiptap/core@2.27.3 @tiptap/starter-kit@2.27.3
  node_modules/.bin/esbuild fixture.js --bundle --minify --outfile=fixture.bundle.js
)
BROWSER_LIVE_MEDIA=1 BROWSER_EDITOR_FIXTURE="$PWD/deps/mv2/editor-test/fixture.bundle.js" \
  python3 -B scripts/test_draft_media.py
```

## One interface, two data paths

Keep the contract in a small Rust crate with no Rune or engine dependencies.
Use a versioned, length-delimited protocol over private local IPC. Bootstrap
with inherited handles or a per-launch credential, restrict peers to the
current user and give the UI only the frame channels it needs. No listening
debug port. Start with a Rust host around each upstream API and a narrow C
bridge where needed. Avoid passing Rust objects or pointers between binaries.

```text
SetEngine   (tab, expected_generation, request_id, auto | pinned(engine))
TabEngine   (tab, generation, preference, active_engine, reason, pending_engine)
Hello       (protocol_range, build_id, engine, port, capabilities)
CreatePage  (tab, generation, partition, viewport)
Attach      (tab, generation, consumer_epoch, surface_formats)
Navigate    (tab, generation, navigation_id, url)
Input       (tab, generation, viewport_epoch, event)
SetViewport (tab, generation, viewport_epoch, logical_size, scale, visibility)
History     (tab, generation, back | forward | reload | stop)
Committed   (tab, generation, navigation_id, document_id, url, security, back, forward)
FrameReady  (tab, generation, document_id, consumer_epoch, viewport_epoch, slot, serial, damage)
Release     (tab, generation, consumer_epoch, slot, serial)
Detach      (tab, generation, consumer_epoch)
ClosePage   (tab, generation)
```

The first two messages run between Rune and the session owner. Only the
session owner resolves the engine and sends commands to the selected host.
Reject a stale picker action if its tab has closed or changed generation.
Also specify events for title, loading, cursor, popups, dialogs, permissions,
downloads, accessibility, crashes and unsupported actions. Correlate requests
and responses. Reject unknown versions, stale generations and invalid lengths.
Bind prompts to the initiating frame origin and navigation. Revoke outstanding
requests on navigation or teardown. Only the engine's trusted navigation event
updates the committed origin in chrome. Page scripts never get the control channel.

The adapter must correlate a presented frame with a committed document.
A paint callback arriving after a navigation event is insufficient evidence.
If the port lacks document IDs on frames, require a compositor fence or a
port-specific patch. Hide stale pixels behind a trusted loading surface until
the association is established. Return stale leases without presenting them.

### Rendering

On macOS, Chromium tabs opt into the [live compositor patch](../engines/patches/cef/mac-page-layer.patch)
through trusted browser creation metadata. CEF gives the windowless view an
accelerated widget. When Viz supplies a Core Animation context, the host sends
its ID on the tab’s control pipe. The GPU process updates this tree directly.
Context changes and restored views publish a new binding. Matching frame
sizes release CEF’s resize hold even when there is no paint callback.

The [AppKit bridge](../crates/browser/src/page_layer.m) hosts the tree in
a Rune native view beneath the canvas, clipped to the page and pinned at the
top left. Rune retains input, focus and overlays. macOS exposes `CALayerHost`
as a private interface. Browser checks its availability at runtime. Setting
`BROWSER_PAGE_LAYER=0` opts out. DevTools and extension popups also use the
[shared texture transport](../crates/protocol/src/metal.m). When Viz cannot
provide a remote context, CEF can resume frame capture.

On Apple silicon macOS the [Firefox bridge](firefox-runtime.md) places
WebRender's IOSurface-backed layer tree in a per-tab Core Animation context.
The hidden Firefox window owns the context for the lifetime of the tab. Rune
uses the same native view as for Chromium. The Firefox Toolbox and document
share a single layer. When a tab is hidden, Firefox deactivates its document
and defers size changes until it becomes visible. Headless runs and explicit
layer opt-outs use a separate JPEG stream.

Rune sends each page’s logical size and display scale together. The Chromium host
reports the scale through CEF screen info and keeps input in logical units.
For captured frames, CEF lends an IOSurface to the paint callback. The host
completes one Metal copy into a BGRA IOSurface before returning it to Chromium.

The [macOS CEF patch](../engines/patches/cef/mac-display-link.patch) directs
Viz to use the display that matches CEF’s screen rectangle. A windowless
page has no native window from which to obtain a display ID. Rune reports
screen position separately from local input coordinates. The UI combines
position, size and scale changes for each surface and suppresses duplicate
updates. The host chooses the display with the largest overlap. Moving a
window within the same display leaves its capture size alone.
The shared-texture host
requests up to 120 captures per second and disables Chromium’s separate
`ThrottleMainFrameTo60Hz` feature. VSync, visibility and idle throttling
stay enabled.

[Windowless macOS input](../engines/patches/cef/mac-input-clock.patch) uses
Chromium’s monotonic clock at the host. The AppKit event in the helper process
can be absent or belong to an earlier interaction. Host timestamps therefore
exclude the preceding Rune dispatch and pipe transit. The [foreground benchmark](../scripts/latency/run.py)
starts its clock before posting the input to Rune. The default
[background benchmark](../scripts/latency/background.py) bypasses both desktop
input paths and measures engine input through the GPU process’s Core Animation
commit. It uses the Chromium host’s native page layer with a virtual display.
These measurements have different start and end points.

The app and the headless launcher share [GPU startup settings](../crates/browser/src/host/gpu.rs).
On macOS native pages the host skips Chromium’s bundled field trial testing
configuration and explicitly disables `TreesInViz`. The renderer retains
the layer tree and submits compositor frames to Viz. This avoids sending
display tree updates across processes for each input. With `ManualBeginFrame`,
the renderer can start the first frame after idle locally while waiting for
Viz to resume ticks. GPU rasterization and Core Animation presentation remain
enabled.

On the macOS shared-texture host with native layers enabled, the
[renderer scheduler](../engines/patches/chromium/late-wake-deadline.patch)
gives a pending commit a short opportunity to finish when an idle renderer
receives a missed display tick just before its deadline. Only the late deadline
for an otherwise empty frame can move. Its minimum is anchored to frame arrival
and capped at the smaller of 2 ms and a quarter refresh interval. A ready tree
can draw immediately. A newer pending tick, a scroll deadline or an active
redraw uses the normal scheduling rules.

The same host enables [larger GPU tiles](../engines/patches/chromium/viewport-gpu-tiles.patch)
for complex repaints. Chromium normally splits a full-width viewport into
four horizontal strips. `BrowserLargerGpuTiles` tries one strip, then two,
when that reduces the strip count and the padded candidate fits within
4,194,304 pixels. Otherwise Chromium keeps its usual sizing. The budget
limits each enlarged tile to 16 MiB of BGRA8 or 32 MiB of RGBA16F pixels
before row alignment. It does not bound total GPU memory. Fewer strips
reduce command encoding and surface handoffs, but a small invalidation can
touch a larger resource and scrolling can bring more offscreen pixels into
memory. The existing raster tasks, synchronization and compositing stay in
place. Check both complex workloads and scrolling when changing this policy.

For a [single pending GPU tile](../engines/patches/chromium/inline-gpu-tile.patch),
`BrowserInlineGpuTile` lets the idle compositor encode a simple repaint itself
and keep the usual asynchronous activation and draw notifications. It only
accepts new dependency-free tasks blocking activation, with at most 16 paint
operations and a 4 KiB top-level display list. Images, text, effects, complex
paths, active-tree redraws and smoothness-priority work stay on the worker
path. The GPU still performs the rasterization. Retire this path if upstream
can encode these batches without the worker handoff.

On macOS 14 and later, a layer with a single opaque rounded fill can
[draw a solid quad with a rounded mask](../engines/patches/chromium/rounded-fill-quad.patch).
The renderer sends the current color and corner radius to Viz on each frame.
The corners remain transparent for occlusion. This avoids allocating and
painting a texture for the fill even when both values change. The compositor
antialiases the curved edge, so edge pixels can differ slightly from a tile.

`BrowserRoundedFillQuad` requires a full-layer recording with equal circular
radii, unit recording scale, integer translation and no existing mask or
transform animation. It excludes text, images, effects in the paint flags,
backdrop masks and canvas drawables. Both raster queues consult the same
eligibility check as quad submission. Chromium keeps the tile layout and
invalidations current, and uses the invalidated bounds for damage because no
tile task completes. A rotation or more complex paint returns to tiled drawing.

The host pairs that feature with
[native rounded fill colors](../engines/patches/chromium/native-rounded-fill.patch).
For opaque sRGB fills with rounded corners and no surface, Chromium uses the
Core Animation layer’s background color directly. This avoids allocating
a small IOSurface for every new color. Extended colors and render-pass
content keep their original handling. On older systems both features stay
off and the layer follows the normal tile path.

For a repeated solid rectangle, rounded rectangle or oval,
[shape reuse](../engines/patches/chromium/reuse-shape-raster.patch) compares
the entire layer with the last write to the GPU surface Chromium assigned.
Each raster provider remembers at most eight descriptions and holds no extra
surfaces. A match requires the same mailbox, write token, geometry, paint,
raster bounds, transform and playback settings. The provider still waits on
the returned sync token and issues a new export token. Only the redundant
draw commands are skipped. Other content invalidates that surface’s entry.

On macOS, [idle overlay release](../engines/patches/chromium/prompt-overlay-release.patch)
checks retired overlays after 80 ms of inactivity. Chromium still checks for
pending swaps, outstanding readers and WindowServer use before releasing
an overlay. Recycling the backing sooner lets a subsequent repaint use it.

The [SVG patch](../engines/patches/chromium/svg-path-encoding.patch)
packs moves, lines and smooth quadratic endpoints into fixed ten-byte
records with the original command and two native-endian floats. The SVG
number parser accumulates up to seven integer digits in one pass. Those
values fit exactly in a float. Longer integer parts use Chromium’s original
right-to-left rounding order. Signs, fractions, exponents and syntax errors
follow the upstream parser.

With macOS native page layers, [early raster setup](../engines/patches/chromium/early-raster-setup.patch)
lets the GPU acquire a surface while the renderer encodes its paint commands.
For a display list with at least 64 operations, `BrowserStreamRaster` sends
the pending mailbox wait and `BeginRaster` asynchronously before encoding.
That extra message can cost more than it saves for a small damaged region
in a large list. The release token still follows the complete raster payload.
On upgrades, check the `RasterImplementation::StreamRaster` trace event,
tile counts, scroll cadence and latency for the dashboard and feed.

The [find patch](../engines/patches/chromium/find-stale-scroll.patch) cancels
a frame's queued scroll when a new search begins, moves to another frame or
stops. Otherwise a scroll left in an iframe can run after the page's own and
undo it. On upgrades, check whether `TextFinder` cancels `scroll_task_` itself.

The [raster patch](../engines/patches/chromium/early-raster-flush.patch) enables
`BrowserEarlyRasterFlush` for macOS native page layers. When a nonempty tile
batch finishes, Chromium sends queued raster commands to the GPU without
waiting for a reply. The GPU can start work while the compositor prepares the
frame. The normal batching path applies when Graphite defers submission.
Remove this patch if upstream starts flushing at batch completion.

The same macOS host enables Chromium’s `SyncPointGraphValidation`. The GPU
scheduler validates dependencies in its task graph, so the renderer can
send the frame without a synchronous `GpuChannelHost::VerifyFlush` round trip.
`EnableDrDc` gives the display compositor a separate GPU thread on supported
Graphite devices. Chromium’s GPU blocklist and display synchronization still
apply. Both features are experimental in this Chromium revision. Recheck the
trace, including full-page scrolling and canvas updates, on each engine upgrade.

Rune dispatches key and button events before acquiring a drawable. On macOS
the host reads commands on a thread with user-interactive scheduling priority.
The host tracks focus per view so a click can restore focus without refocusing
on every press and release. For forwarded keys and buttons Rune can defer
an idle chrome redraw by up to 8 ms.
A wake or resize ends the hold early. The compositor keeps drawing independently.
Pointer movement, drag updates and wheel deltas also skip chrome layout.
The wheel handler carries
fractional points between events until it can deliver integer deltas to
CEF. It clears the remainder at gesture boundaries and on target changes.

For captured frames, each host has a dedicated Mach endpoint. The host sends the surface right
before the corresponding tab event on the pipe. The UI reader checks the
kernel-supplied sender PID and tab ID and pairs the messages even if the tab
has closed. The Mach right protects the surface in transit. The receiver
increments the IOSurface use count before releasing that right and holds it
until Rune's GPU release callback. The host caches four surfaces, reusing
only idle ones. Eviction releases the host reference while readers retain
their own leases.

The UI registers each tab's Rune surface before sending its create command.
The reader thread publishes each copied frame directly into that surface's single
slot and wakes Rune. A newer frame replaces one the window has yet to draw.
Only control events, favicons and unregistered frames use the three-event
queue. Closing a page removes its surface from the routing table. A paint
already in progress can finish safely on its own reference.

On the fallback path Rune places the last frame at one texel per device
pixel against the top left of the page. The window can follow the pointer
without stretching text. Layout callbacks send the new logical size and
scale immediately, without requesting a second UI layout pass.

During a resize, CEF can send a new compositor image scaled or letterboxed
into the old capture buffer. The Metal host checks the visible, content and
source dimensions before publishing. It accepts undistorted intermediate
sizes even when a newer resize is pending. The Metal copy leaves page pixels
intact and fills a 352-device-pixel margin below and to the right of the
page. For each edge, a GPU pass takes the median of each color channel
across 31 staggered samples from a narrow band inside the page. This keeps
clipped text and thin borders from streaking into the exposed area. The
software reader computes the same colors after receipt.

Rune clips the margins to the viewport. A solid fill approximates complex
backgrounds until the next frame. It costs extra texture memory and cannot
cover an arbitrarily large jump. The Chromium viewport and input coordinates
are independent of these margins.

Other platforms and the software fallback currently send full BGRA frames
over the pipe. For those paths, move to a bounded shared-memory pool with
explicit stride and color space. Drop superseded frames, avoid blocking the
engine on a slow UI and request a fresh full frame on reattach or resize.

[Rune NativeSurface](https://github.com/anomalyco/rune/blob/17f3599fc31c8a31ad2cde8cc20824ce45840d9a/crates/rune-media-surface/src/native_surface/mod.rs)
offers byte frames and platform GPU imports. Prove color, alpha, subpixel text,
scale and lifetime behavior with web content before optimizing. A single full
3840 × 2160 BGRA copy at 60 Hz moves about 1.99 GB/s. Keep the CPU path for
tests and fallback. Measure frame latency, copies, memory and idle CPU per port.

| Platform | Accelerated path to validate | First CI target |
| --- | --- | --- |
| macOS | IOSurface sent by Mach right and wrapped in a compatible CoreVideo buffer | Apple silicon |
| Linux | DMA-BUF with format, modifier, plane descriptors and synchronization | x86-64, X11 and Wayland sessions |
| Windows | Shared D3D texture handle with explicit synchronization | x86-64 MSVC |

GPU frames require a lease until the consumer's GPU work finishes. In particular,
[CEF's accelerated paint callback](https://github.com/chromiumembedded/cef/blob/0b90c4d83ffa46c74dade86a4b1c8e89f057978f/include/cef_render_handler.h#L152-L168)
lends resources only during the callback. Copy into an adapter-owned shareable
resource before returning. Native handles alone do not guarantee zero-copy.

Rune routes address-bar shortcuts first. Forward page input in logical
coordinates with the current scale and viewport epoch. Test keyboard layouts,
IME composition and candidate positioning, high-resolution scrolling, drag
and drop, pointer capture, clipboard, popup surfaces, screen readers and
fullscreen. Offscreen pixels do not provide native text input or accessibility.
Require an accessible page tree or an equivalent platform bridge before release.

## Engine ports

| Choice in the UI | Integration and source build | Gate before offering the engine |
| --- | --- | --- |
| Chromium | Use [CEF windowless rendering](https://chromiumembedded.github.io/cef/general_usage) with Chromium's Blink and V8. Pin CEF, Chromium and depot_tools together. Use upstream dependency sync, GN and Ninja. | Load, interact, resize, display popups and recover a crashed renderer on all three systems. Verify sandboxed helpers in a packaged install. |
| Servo | Wrap [ServoBuilder, WebView and RenderingContext](https://github.com/servo/servo/blob/d3c09dcb1e33f1106af961a2bb2e9db953b1edf8/components/servo/lib.rs#L6-L38) in a separate Rust host. Use the pinned [Servo build workflow](https://book.servo.org/building/building.html) where required. | Prove event-loop wakeups, offscreen paint, input, profile isolation and reattachment. Run beside Chromium without changing Rune. |
| WebKit | Build a pinned [WebKit checkout](https://webkit.org/building-webkit/). Prototype [WPEPlatform](https://wpewebkit.org/about/architecture.html) on Linux, a Cocoa host on macOS and the [Windows port](https://github.com/WebKit/Documentation/blob/main/docs/Ports/WindowsPort.md) on Windows. | Each port must export interactive frames, survive UI replacement and package its own verified runtime. Cocoa and Windows may need upstream patches. Verify the loaded build ID on a clean machine. |
| Firefox / Gecko | Build [Firefox with mach](https://source.firefox.dev/docs/setup/macos_build.html) and maintain a small desktop embedding patch series. The [development runtime](firefox-runtime.md) uses a pinned prebuilt with an AppKit bridge on Apple silicon. | Verify sandboxing, GPU recovery, focus, cross-display resizing and packaging on every platform. [GeckoView](https://source.firefox.dev/docs/mobile/android/geckoview/index.html) targets Android. [WebDriver BiDi](https://source.firefox.dev/docs/remote/index.html) can test the browser but does not supply an embeddable surface. |

“Chrome” here means Chromium. Google Chrome branding, proprietary codecs,
and DRM have separate requirements. [Chrome and Firefox extensions](extensions.md)
are a required part of the Chromium and Gecko ports, respectively. Keep the
native extension services and browser API implementations in those hosts.
The session owner brokers authorized browser operations and Rune displays
the action area, manager and prompts. Retain native MV2 and MV3 execution
and test each runtime independently before claiming compatibility.
A system WKWebView in a [Rune native view](https://github.com/anomalyco/rune/blob/17f3599fc31c8a31ad2cde8cc20824ce45840d9a/crates/rune-shell/src/native_view/mod.rs)
is useful as a macOS comparison. It follows the OS version and dies with its
owning UI process. It cannot satisfy the pinned, independently reloadable
WebKit requirement. Likewise, WebView2 on Windows would exercise Chromium.

## Full DevTools for every tab

Require full page DevTools on **every engine and supported OS**, including
builds that ship only one engine. Keep each engine's specialized panels and
fill gaps with versioned adapter or upstream patches. Rune owns docking,
shortcuts and focus. The engine supplies inspection, debugging and profiling.

### Opening and targeting

- F12, Ctrl+Shift+I or Cmd+Option+I toggles tools for the active tab.
  **Inspect Element** opens the inspector at the clicked page coordinate.
  Account for scale, zoom, scrolling and dock offset. Discard stale clicks
  after a document change.
- Dock below the page by default. Allow resizing, side docking or detaching. Docked tools
  hide with their tab. A detached toolbox stays bound to its original tab
  and displays the engine and URL. Two tabs showing the same URL can have
  independent toolboxes open simultaneously.
- Keep the frontend alive in the host or a dedicated helper with its own
  surface and input channel. Docking or closing tools never reloads the page.
  Route highlights to the correct page. Pausing JavaScript must leave the
  toolbox, Rune and unrelated pages responsive.

### Engine integrations

Chromium’s stock CEF DevTools popup requires a native window. The
[Chromium host](../crates/chromium/src/main.rs) instead resolves the
inspected tab to a CEF browser ID and passes it in native creation metadata.
The inspector has a separate surface ID and uses the normal resize, paint
and input paths. There is no debugging port. [Rune](../crates/browser/src/devtools.rs)
moves the surface and handlers between the dock and a shared window.
Closing the owner tab closes its inspector first.

For **Inspect**, Rune forwards a secondary click in logical page coordinates.
Chromium runs the page’s context menu event and supplies the menu items.
Rune presents them at the corresponding window point and returns the choice
to the matching CEF callback. The [inspection patch](../engines/patches/cef/inspect-element.patch)
retains a weak reference to the source document, checks it is still active
and asks the tab’s DevTools agent to select the node before docking changes
the viewport. An existing docked or detached inspector keeps its session.

| Engine | Frontend and connection |
| --- | --- |
| Chromium | The [CEF patch](../engines/patches/cef/docked-devtools.patch) loads the bundled DevTools frontend in a second Alloy surface. It checks the target profile and DevTools policy, then connects the frontend to the tab’s DevTools agent in process. |
| WebKit | Ship [Web Inspector](https://webkit.org/web-inspector/) from the same WebKit build. Expose the selected page's inspector through the Cocoa, WPE and Windows adapters. Test each port separately. |
| Gecko | Retain the [Firefox Toolbox](https://source.firefox.dev/docs/devtools-user/tools_toolbox/index.html) in the patched Firefox build. Use a [tab descriptor and watcher](https://source.firefox.dev/docs/devtools/backend/actor-hierarchy.html) to follow frame, worker and process changes. |
| Servo | Bundle a compatible Firefox Toolbox runtime even when Gecko browsing is excluded. Connect it to [Servo's debugging backend](https://servo.org/blog/2026/06/30/may-in-servo/). Pin and test the pair. Extend missing protocol handlers and instrumentation. The page continues running in Servo. |

**Known gap.** The [Servo 0.9.0 memory actor](https://github.com/servo/servo/blob/d3c09dcb1e33f1106af961a2bb2e9db953b1edf8/components/devtools/actors/memory.rs#L48-L60)
returns constants for timeline memory measurements. Replace them with real
measurements and validate heap inspection separately. Prototype each port's
toolbox and debugging backend alongside its first interactive page.

### Session lifetime and access

Bind an opaque toolbox session ID to the profile partition, tab ID, engine
host instance and page generation. The session owner handles open, close,
inspect, dock and reattach. Carry native debugging traffic directly between
the trusted frontend and backend over private IPC. Preserve engine-specific
commands. Scope target discovery to that page and its related contexts.
Never expose debugger access to websites or a public TCP listener.

| Event | Toolbox behavior |
| --- | --- |
| Same-engine navigation | Follow the tab across documents and process changes. Honor native preserve-log and breakpoint settings. |
| Rune HMR or UI replacement | Reattach both surfaces. Keep the console, breakpoints, current pause and active recordings alive. |
| Engine switch | If tools are open, prepare the new inspector. On success revoke the old session, clear old target data and show the new toolbox in the same dock. On failure retain the original session. |
| Engine restart or crash | Mark affected sessions disconnected. Reopen tools with fresh IDs on replacement pages and indicate lost recordings or debugger state. Other sessions stay attached. |
| Tab or private session closed | Revoke handles, close toolboxes and release buffers. Discard private logs and recordings. |

### Full-feature acceptance tests

Run the shipped tools on all three platforms. Track results by engine, port
and frontend revision. Missing or simulated functionality keeps a combination
experimental. Verify these workflows alongside each native panel inventory.

| Area | Required proof |
| --- | --- |
| Elements and CSS | Pick and highlight a nested element, edit markup and styles, and verify computed layout and accessibility properties. |
| Console and debugger | Evaluate in a selected frame, expand objects, resolve source maps, break on exceptions, inspect scopes, step and resume in page and worker code. |
| Network | Inspect headers, bodies, timings, redirects, cache behavior, WebSocket frames and throttling against a controlled server. |
| Storage and application | Inspect and edit cookies, local and session storage, IndexedDB and caches. Inspect service worker lifecycle and storage isolation. |
| Performance and memory | Record known script, layout and paint work. Compare heap snapshots around a controlled allocation and identify retained objects. Check measurements against the workload. |
| Responsive mode | Change viewport, scale and touch emulation. Verify page-observed dimensions, input and inspector hit testing. |

## Switching a live tab

1. Resolve the target capability and profile. Keep the original page visible.
   Offer **Open in another engine** as the safe comparison action. Warn before
   discarding work and honor the old page's close veto for a replacement.
2. Create a candidate generation in the target host. Reopen only an eligible
   HTTP(S) GET URL with a user-authorized navigation. Never replay a POST,
   request body, authorization header, file grant, blob URL or privileged page.
   When eligibility is unknown, offer a blank tab or explicit new navigation.
3. Wait for a committed navigation and a frame from that document. Check that
   the request still owns this tab's pending switch. Commit the preference,
   engine badge, surface, toolbox binding, address, security indicators and input routing
   together. On cancellation, timeout or failure, destroy the candidate and
   keep the original preference and page. A newer choice or navigation
   supersedes the pending request. Closing the tab cancels both generations.
   On success, retire only this tab's old page and ignore late events.
4. Keep bookmarks and the global visit log in the session owner. Back and
   forward follow the active engine's own stack. Store website data separately
   by profile and private session. Each engine keeps its own store, and
   [a broker](firefox-runtime.md#shared-site-data) keeps the copies equal.
   JavaScript heaps, open sockets and forms stay with the old page.

## Hot reload contract

`cargo dev` starts the session owner outside the UI watch process. Every new
UI receives a snapshot plus an ordered stream of changes since that snapshot.
It subscribes to visible surfaces and requests a repaint without calling
`Navigate`. Keep tab selection, window geometry and omnibox drafts in session
memory. Ignore stale UI commands after ownership transfers. Keep only one UI
authorized to deliver input at a time.

| Edit | What gets replaced | What stays live |
| --- | --- | --- |
| Theme, icons, other watched assets | Swap validated resources and invalidate Rune layout or paint | Window and pages |
| Compatible Rune function body on macOS and Linux | Apply a guarded Rune hot patch | Window, Rune state and pages |
| Structural UI edit or Windows Rust UI edit | Build a replacement UI, reconnect and transfer focus once ready | Session, engines and pages. The native window can be recreated. |
| Engine host, upstream pin or patch | Stage a new package and restart only hosts using the affected build | Rune and all other engines. Affected pages reload from safe session metadata. |
| Breaking protocol or session-owner change | Coordinated restart of incompatible processes | Durable session metadata only |

[Rune's CLI](https://github.com/anomalyco/rune/blob/17f3599fc31c8a31ad2cde8cc20824ce45840d9a/crates/rune-cli/README.md#L20-L22)
uses guarded hot patching with the hot feature and the matching Dioxus CLI,
and defaults to watch-and-restart on Windows. Use the pinned Rune CLI for UI
edits where supported. Its restart path may have a window gap. On Windows use
a versioned executable per rebuild to avoid replacing a running file. When
possible, wait for the replacement's first frame before closing the old UI.

A failed compile leaves the running package intact. For an engine update,
smoke-test the new build with a disposable profile first. Prompt before
discarding unsaved work. Drain the old host and release its profile lock before
starting its successor. Preserve the old package and account for profile schema
changes before rollback. Never run two writers on the same profile. Never
unload a live native engine library in place.

## Repository and build boundary

```text
Cargo.toml                      workspace, default members browser and browser-ui
Cargo.lock / rust-toolchain.toml
.cargo/config.toml              task aliases and absolute cache root via relative env
apps/browser/                   session owner, main executable and thin build.rs
apps/browser-ui/                Rune app with hot feature, no engine dependencies
crates/session/                 tabs, profiles, policies, recovery
crates/devtools/                toolbox routing, docking state and target lifetimes
crates/protocol/                versioned IPC messages and capability negotiation
crates/surfaces/                buffer leases and platform import/export
crates/engine-build/            shared resolver, verifier, patcher and recipes
xtask/                          dev, engine, bundle
engines/lock.toml               exact upstream revisions and recipe inputs
engines/<engine>/               adapter source, build flags and per-port recipes
patches/<engine>/<target>/      series file and ordered Git patches
artifacts/                      signed manifest or pinned manifest digests per target
deps/                           ignored mirrors, worktrees, build dirs, runtime packages
target/                         Cargo outputs and release staging
```

Keep upstream trees and engine hosts with heavy native dependencies outside
the root Cargo graph. A standalone host can have its own locked Cargo workspace.
Build it only after materializing its dependencies, with a separate target
directory. A root path dependency into a missing checkout would fail during
Cargo resolution, before a build script could fetch it.

Use Rust for orchestration and native host builds per OS. Zig can help compile
small C shims where tested. Skip it as a required dependency. Chromium needs
[its own build tools and SDK](https://chromium.googlesource.com/chromium/src/+/main/docs/mac_build_instructions.md),
Firefox and Servo have their own bootstrap steps, and WebKit's requirements
depend on the port. A prebuilt hit should need only the Rune platform baseline,
Rust and access to the locked dependencies. A cold source build can be large.

### Example lock entry

This is a real revision relationship from
[CEF's compatibility file](https://github.com/chromiumembedded/cef/blob/0b90c4d83ffa46c74dade86a4b1c8e89f057978f/CHROMIUM_BUILD_COMPATIBILITY.txt)
and the [resolved Chromium tag](https://chromium.googlesource.com/chromium/src/+/refs/tags/160.0.8195.0).
It illustrates the schema. Select a supported [CEF release branch](https://chromiumembedded.github.io/cef/branches_and_building)
and test each platform before publishing any packages.

```toml
[chromium]
repository = "https://chromium.googlesource.com/chromium/src.git"
revision = "8bf4bf72b922b0fa9ef0b6e09f0438f8d11dab68"
version = "160.0.8195.0"
cef_repository = "https://github.com/chromiumembedded/cef.git"
cef_revision = "0b90c4d83ffa46c74dade86a4b1c8e89f057978f"
depot_tools_repository = "https://chromium.googlesource.com/chromium/tools/depot_tools.git"
depot_tools_revision = "2e69d2953ddf4a4c671c701773991ff68475db00"
series = ["patches/chromium/cef/series", "patches/chromium/src/series"]
```

Pin Rune separately in Cargo and install its CLI at the same revision.
The API references here use `17f3599fc31c8a31ad2cde8cc20824ce45840d9a`.
Only the update command may resolve a moving branch or tag. Record the
resolved dependency graph, upstream patch inputs, tool versions, SDK baseline
and per-target flags in the recipe. Normal builds never move pins or edit
tracked files.

### What happens during cargo build

1. **Select.** Read the requested target, profile and engines, defaulting to
   Chromium. Use Cargo's `TARGET` for artifact selection. Reject
   unsupported cross-builds before fetching. Set a repository-relative
   [Cargo environment variable](https://doc.rust-lang.org/cargo/reference/config.html#env)
   for the ignored cache. Pass that absolute path through to dev tools.
2. **Compute identity.** Hash a canonical recipe containing exact source and
   dependency pins, ordered patch targets and bytes, build scripts, flags,
   toolchain and SDK identity, target, port, runtime ABI and build mode.
   Hash the adapter and protocol separately so a small adapter edit can reuse
   an unchanged engine SDK. Include the DevTools frontend, runtime, backend
   patches and protocol versions in the final package key alongside both hashes.
   UI code and unrelated engines never enter either hash.
3. **Reuse or fetch.** Lock per key. Reuse a complete verified local package.
   Otherwise look up that exact key in the trusted artifact index. Verify the
   manifest against a repository-pinned trust root and check target, key,
   archive length and SHA-256 before extraction. Reject escaping paths and links.
   Validate the extracted file inventory, then atomically publish the package.
   An arbitrary upstream binary cannot stand in for a patched build.
4. **Build on a miss.** If no matching prebuilt is published, check required
   tools and disk space, then fetch pinned Git objects into ignored mirrors.
   Create isolated worktrees and verify HEAD. Follow upstream dependency sync
   and patch order. For CEF, apply local CEF changes before its own Chromium
   patch phase, then local Chromium changes after that phase and before GN.
   Apply each declared patch with a strict check against its intended tree.
   Stop on drift and report engine, revision, patch and failing hunk. Never
   reset a developer's checkout. Run the port's native recipe, stage and smoke
   test the runtime, then publish atomically under its key.
5. **Connect.** Write a small runtime registry into `OUT_DIR`. The session
   executable embeds that registry and resolves local packages by key. Watch
   the lock entries, selected series and patches, build inputs, environment
   overrides and completion markers. Exclude mutable worktrees and build logs.
   A cache hit leaves the marker untouched. If a cached file disappears,
   invalidate its receipt and repair it or give an actionable error.
6. **Package.** A separate post-link task gathers Cargo's executable outputs
   and the selected runtime closures. Preserve nested helper layouts, resource
   paths and permissions. Replace development paths with bundle-relative lookup,
   include required notices, sign nested code before the enclosing macOS app
   and test a relocated install on clean machines. See Apple's
   [code signing guidance](https://developer.apple.com/library/archive/technotes/tn2206/_index.html).

**Fail closed on invalid artifacts.** A bad signature, digest mismatch or
wrong target is an error. A network failure should explain how to retry or
choose a source build explicitly. Offer a prebuilt-only mode for laptops and
CI jobs with a time budget, plus an explicit offline mode that forbids every
resolver and upstream tool from fetching. Never install system packages silently.

[Cargo build scripts](https://doc.rust-lang.org/cargo/reference/build-scripts.html)
run before linking and recommend writing only under `OUT_DIR`. The shared
`deps/` cache is a deliberate project-level exception to support the requested
workflow. Limit writes to that cache and `OUT_DIR`. A pure Cargo alternative
is to put all engine outputs under `OUT_DIR` and give up the stable checkout
path. The default build produces a runnable development layout. Producing a
relocatable signed installer needs the post-link task.

Build scripts may also run during editor checks. Keep `cargo check -p browser-ui`
and protocol tests independent of engine resolution. Give editors a specific
lightweight check command. Avoid running a nested Cargo build on the parent's
target directory or inheriting its jobserver blindly. Cap native parallelism.

### Publishing and maintenance

For each supported target, CI builds trusted release recipes from source,
verifies the patch stack, runs the same integration tests and publishes
immutable artifacts with signed provenance. Keep signing credentials away
from unreviewed patch builds. New patch sets miss until CI publishes matching
artifacts. Without a populated index, the first build falls back to source.

Track security releases for every shipped engine. Update pins in a review
branch, reapply and minimize patches, record the purpose and removal condition
of each patch, rerun the matrix, then promote the new manifest. Block shipping
a stale or unsupported engine independently of the others.

## What to prove first

Run each milestone on macOS, Linux and Windows. Keep it possible to ship a
smaller engine set if a port fails these tests.

1. **The live-page test.** Launch one CEF tab against a local fixture with
   a random in-memory document ID, text field, timer and WebSocket. Change the
   Rune toolbar, then replace the UI process. Assert the same document ID,
   field value, uninterrupted socket and advancing timer. The server must see
   one document request. Repeat with background tabs, resize and high DPI.
2. **The build test.** Build a clean checkout from a verified package, then
   force a source build with a visible test patch. Compare build IDs and test
   behavior. Check offline reuse, parallel builds, patch invalidation, tampering,
   missing cache files and a clean Git status. A UI edit must compile no engine.
3. **The per-tab test.** Open the same fixture in three tabs of one window.
   Route two to Chromium via Auto and pin the third to Servo. Switch only
   the second to Servo while the first is focused. Verify the first and
   third keep their document IDs and sockets. Replace Rune and verify all
   three bindings. Change a Servo patch and confirm only Servo hosts restart.
   Test a pin overriding a site rule, redirects, an unavailable engine,
   rapid choices, late frames, private storage and a form that must never
   be replayed. Count requests to catch dispatch to the wrong engine.
4. **The difficult ports.** Prototype a WebKit and a Gecko frame, input and
   reconnect path before investing in browser features specific to either.
   Mark each platform independently as experimental until it passes the same
   tests, accessibility checks, sandbox verification and packaging checks.
5. **The DevTools test.** Open two identical URLs under different engines.
   Pause one, detach its toolbox, reload Rune and inspect the other. Check
   console targeting, session isolation and switching with both toolboxes open.
   Run the full panel tests on each single-engine package offline against
   local fixtures, without an installed browser or external developer tools.
6. **The distribution test.** Install on clean machines with no checkout.
   Test first launch, GPU fallback, IME, accessibility, profile upgrades,
   crash recovery and a signed engine update.

### Evidence so far

A disposable macOS fixture using Cargo 1.99.1 exercised a local digest-checked
executable, a rejected tampered file, a missing prebuilt followed by checkout
of a pinned Git commit and patch application, and a UI-only source edit.
Watching a newly generated executable caused an extra build-script invocation.
Reusing the immutable result without rewriting it allowed Cargo to report a
fresh build. The browser now also builds patched Chromium and exercises
Metal transport on Apple silicon. Signed downloads, UI reattachment,
Linux and Windows GPU transport and cross-platform packaging remain open.
