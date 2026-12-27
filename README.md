# Browser

A Rust browser prototype with a Rune window and a separate Chromium Embedded
Framework (CEF) process. Chromium is the default engine. On Apple silicon
macOS, [experimental Firefox tabs](#firefox-tabs) can run alongside Chromium
in the same window. Rune hosts live Core Animation layers from both engines on Apple silicon.

## Run

The browser starts with a persistent profile and uBlock Origin enabled.
Use Rust via rustup, Python 3.9+, a native C++ toolchain, CMake and Ninja.
A fresh checkout also needs the [Chromium source build prerequisites](#custom-chromium-with-manifest-v2).
On Apple silicon the tested setup used Xcode, CMake 3.31.10 and Ninja 1.13.2. If those two
build tools are missing on macOS, `uv venv deps/tools` followed by
`uv pip install --python deps/tools/bin/python cmake==3.31.10 ninja==1.13.2`
installs them locally. The workspace picks them up automatically on macOS.

```sh
cargo build
cargo run
```

On macOS, `cargo run` and `cargo dev` launch the UI as **Browser** in the Dock.
The launcher stages `browser-ui/Browser.app` beside the build output.
Chromium runs in the background. The `server` label in the development
terminal belongs to the hot reload runner.

A new profile starts on a blank tab. Pass a URL with `cargo run -- https://example.org`
to open it alongside any [restored tabs](#session-restore-and-crash-recovery).
Use the plus button for new tabs and the grid to switch between open tabs.
Cmd/Ctrl+L, T, W and R focus the address, open a tab, close a tab and reload
respectively. Each loading tab shows a spinner. Reload becomes Stop while
the active page loads. Escape cancels an address edit or stops a page load
when the page has focus.

Right-click a tab to duplicate, pin, mute or close it, or to close other
tabs or tabs to its right. Bulk closes skip pinned tabs. Drag to reorder
within the pinned or unpinned group. Pinned tabs come first. Pin and mute
state survive session restore and reopening a closed tab. A duplicate has
its own navigation history. Duplication is unavailable for POST results and
extension pages.

Click the sliders to the left of the address to see the loaded origin and
engine. On HTTPS pages, the panel shows the certificate chain Chromium
reports, including the root when available. Choose any certificate to see
its issuer, validity dates, public key information and SHA-256 fingerprint.
Use **Copy chain as PEM** for the full chain in site-first order, or
**Copy certificate as PEM** for the selected certificate.

Camera, microphone, location and notification requests appear under the
address bar with the requesting origin. Choose **Block**, **Allow** or
**Allow once**, or dismiss with Escape. Camera and microphone grants apply
to that request. To clear Chromium’s location and notification decisions
for the current site, click the sliders and choose **Reset location and
notifications**, then reload. The operating system can still deny access.
Browser accepts requests from the loaded HTTPS origin or local development
sites on localhost and loopback. It does not grant screen capture.

Right-click a page element and choose **Inspect** to select it in the
Elements panel. This reuses the tab’s open inspector, even in a separate
window. Pages that handle the right-click themselves can replace this menu.

Use the code icon, F12, Cmd+Option+I or Ctrl+Shift+I to toggle Chromium
DevTools below the active tab. In narrow windows, use the three-dot menu.
Drag the DevTools header to resize the pane. The arrow at the right opens
the same inspector in its own window. Use the bottom-dock icon there to
return to the inspected tab and dock it again. Each inspector stays with
its page when you switch tabs. Closing DevTools leaves the page running.

The star or Cmd/Ctrl+D toggles a bookmark for the loaded page. Click its
favicon to revisit it or use **All Bookmarks** to see titles. Cmd/Ctrl+Shift+B
toggles the bookmarks bar. The three-dot menu shows the current profile.

## Keyboard shortcuts

The browser menu lists the DevTools shortcuts for the current platform.
The picker and Console open the active tab’s inspector or reuse it wherever
it’s docked. Shortcuts inside a detached inspector target its own page.

| Action | macOS | Windows and Linux |
| --- | --- | --- |
| Toggle DevTools | ⌥⌘I or F12 | Ctrl+Shift+I or F12 |
| Toggle element picker | ⇧⌘C or ⌥⌘C | Ctrl+Shift+C |
| Open Console | ⌥⌘J | Ctrl+Shift+J |
| Pop out or redock open DevTools | ⇧⌘D | Ctrl+Shift+D |
| New private window | ⇧⌘N | Ctrl+Shift+N |
| Downloads | ⇧⌘J | Ctrl+J |
| Settings | ⌘, | Ctrl+, |
| New tab | ⌘T | Ctrl+T |
| New tab in the other engine | Hold ⌘T | |
| Reopen closed tab | ⇧⌘T | Ctrl+Shift+T |
| Find in page | ⌘F | Ctrl+F |
| Next match | Enter or ⌘G | Enter, Ctrl+G or F3 |
| Previous match | ⇧Enter or ⇧⌘G | Shift+Enter, Ctrl+Shift+G or Shift+F3 |
| Close Find | Esc | Esc |
| Browsing history | ⌘Y | Ctrl+H |
| Focus address | ⌘L or F6 | Ctrl+L or F6 |
| Back / forward | ⌘[ / ⌘] | Alt+Left / Alt+Right |
| Next / previous tab | Ctrl+Tab / Ctrl+Shift+Tab | Ctrl+Tab / Ctrl+Shift+Tab |
| Select tab 1–8 / last tab | ⌘1–8 / ⌘9 | Ctrl+1–8 / Ctrl+9 |
| Reload | ⌘R or F5 | Ctrl+R or F5 |
| Reload ignoring cache | ⇧⌘R or Shift+F5 | Ctrl+Shift+R or Ctrl+F5 |
| Zoom in / out / reset | ⌘+ / ⌘− / ⌘0 | Ctrl++ / Ctrl+− / Ctrl+0 |

Choose **Find in page** from the browser menu or use the shortcut to search
as you type. Press the shortcut again to select the query. Each tab keeps
its own search in memory. The bar moves out of the way of the active match
without changing the page size.

## Page rendering

On macOS, `cargo run` and `cargo dev` enable accelerated page and uBlock popup
rendering by default. Chromium receives the window scale separately from the
logical viewport. A 1160 × 680 page on a 2× display renders at 2320 × 1360.
Pointer coordinates stay in logical points when moving between displays.

On macOS, the window hosts Chromium’s GPU compositor beneath the Rune UI.
Chromium updates the page directly at up to 120 Hz. Rune dispatches keys and
mouse buttons immediately. Forwarded page input skips toolbar layout.
Slow trackpad movement accumulates until Chromium can scroll a whole point.

The live layer stays pinned to the top left and clips to the page during
resize. Set `BROWSER_PAGE_LAYER=0` to use the shared IOSurface fallback,
which also handles DevTools and extension popups. This fallback keeps the
last page frame at its native scale, anchored
to the top left. Shrinking crops the old frame. As the window grows, Rune
can reveal up to 352 extra device pixels along the bottom and right edges
until Chromium repaints. Each margin uses a solid background color sampled
near that edge so partially visible letters cannot stretch into streaks.
The temporary fill never changes the page’s CSS size. The Metal host skips
temporarily scaled or letterboxed captures.
The reader thread updates the page independently of the tab strip and toolbar.

On the fallback path the host copies each borrowed texture on the GPU and passes
the completed IOSurface to Rune. The [rendering design](docs/architecture.md#rendering)
describes ownership. If the Metal connection cannot start, the host falls
back to BGRA frames over the pipe. Linux and Windows still use this byte path.

```sh
BROWSER_RENDER_TRACE=1 cargo run -- --temporary
BROWSER_PAGE_LAYER=0 cargo run -- --temporary
BROWSER_GPU=0 cargo run -- --temporary
cargo test -p browser live_layer_ -- --ignored --test-threads=1
cargo test -p browser scroll_cadence -- --ignored --nocapture
cargo test -p browser metal_retina_animation -- --ignored --nocapture
cargo test -p browser resize_sweep -- --ignored --nocapture
```

The debug trace reports the viewport and live layer attachment. For copied
frames, it reports the first timed GPU draw and counts distinct frames Rune
submits. The live layer tests check context handoff, page clicks, keyboard
input and consecutive resizes. The reload test holds the viewport fixed
and checks that each replacement document supplies a new layer, even when
Chromium created the layer before making that document visible. The fallback scroll test
runs [a local page](crates/browser/tests/scroll.html) for five seconds,
discards the first second, then checks that frame delivery settles at idle
and resumes on wheel input. Open the same file in another browser to compare
animation callback rates in the tab title. Neither the page nor the test
measures physical display presentation or input-to-screen latency.

`BROWSER_GPU=0` forces byte transfer for diagnosis. It leaves
Rune's window compositor and Chromium's internal GPU settings alone.
The macOS animation test checks for text streaks during rapid horizontal
growth and reports host frame delivery, which can differ from the window's
presentation rate. The resize test drives 180 viewport
changes through Rune with an animated Chromium page. It times UI processing,
reports edge coverage and checks that the page reaches the final Retina size. Its timings exclude the
window system and display presentation.

## Profiles

```sh
cargo run -- --profile work
cargo run -- --temporary
cargo run -- --no-ublock
```

The [profile manager](crates/browser/src/profile.rs) reopens `default` unless
you select another name. Use 1–64 ASCII letters, digits, underscores or
hyphens, starting with a character other than a hyphen. Names are lowercase.
Each profile has its own Chromium data, persistent cookies, site storage,
uBlock settings, bookmarks, browsing history, bookmarks-bar preference and saved session.
Only one process may write to a profile at a time.

On macOS the default directory is
`~/Library/Application Support/dev.fcjr.browser/profiles/profile-default`.
Linux uses the local XDG data directory and Windows uses Local App Data.
Set `BROWSER_DATA_DIR` to an absolute directory to override the app data
root. Keep its path stable because the unpacked extension ID depends on it.
`--temporary` creates a separate directory for the session and removes it
on normal shutdown. Temporary data may survive a crash.

This unsigned prototype uses a mock Keychain on macOS. It never needs
Chrome Safe Storage or your installed browser's profile. Keep sensitive
data out of development profiles. Widevine is not installed.

### Private windows

Choose **New private window** from the menu. Each private window runs a
separate Chromium process with a fresh temporary profile. It inherits your
choice of appearance, search engine, history recording and whether uBlock is enabled.
Cookies, site storage, uBlock settings, bookmarks, history and closed tabs
stay separate even between two private windows. uBlock is the only
extension that runs there. Browser keeps history and preferences in memory and skips
session recovery. It removes the temporary profile on normal close.
A crash may leave temporary files on disk. Files you save remain where
you put them.

### Settings and search

Open **Settings** to choose a search engine, show or hide the bookmarks
bar, control session restore and pause history recording. New profiles
open addresses only. Choose DuckDuckGo, Google, Bing or Brave Search to
search for words with Enter. Suggestions are generated locally. Turning
off history recording keeps existing visits until you clear them. Turning
off session restore keeps pinned tabs alongside a new tab or the URL you
passed at launch. You can still recover tabs after a crash.

Under **Appearance**, choose System, Light or Dark for the browser's own
windows. System is the default and follows macOS as it changes. A private
window starts with your choice. Web pages always follow the macOS setting.

### Downloads

Chromium can begin receiving bytes in the profile before you answer.
Choose **Save as…** to approve a download and select its destination.
Open **Downloads** to see progress, pause, resume, cancel or retry a
transfer. Keep the originating tab open until it finishes. Closing it
cancels pending transfers. **Show** reveals the saved file in the file
manager. The list lasts for the current window. Clearing it leaves saved
files in place.

## Browsing history and autocomplete

Choose **History** in the browser menu or press **⌘Y** on macOS or
**Ctrl+H** on Windows and Linux. Search by title or URL, select a visit
to open it, or use the × beside a visit to remove it. **Clear all…** asks
for confirmation and removes every visit in the profile, including visits
outside the current search. Bookmarks, open and recently closed tabs,
Back/Forward entries and site data are separate.

The address bar matches local history, bookmarks and other open tabs as
you type. A selected suffix completes a familiar HTTPS host or path.
Keep typing to replace it, press Right to accept it, or press Backspace
to remove it. Up and Down select a suggestion, Enter opens it, and Escape
restores the current URL. Down in an empty field lists recent destinations.
**Switch to tab** activates an existing page without reloading it. Typing
does not send a query to a search service. With a search engine selected,
pressing Enter on a bare word searches for it. Use `https://intranet` or
`intranet/` to navigate to a single-word host. Browser rejects recognizable
local paths such as `Documents/My File.pdf`. Ambiguous text such as
`Notes/Meeting minutes` can still be treated as a search.

Each named profile keeps the latest 10,000 eligible visits in
`history.sqlite3`, including titles, timestamps and full URLs with query
strings and fragments. The log skips non-web pages, credential-bearing
URLs, URLs over 8 KiB, POST submissions and automatic restoration of a
saved page. A temporary session keeps this log in memory only.

## Session restore and crash recovery

Quit Browser or close its main window to reopen the same tabs next time.
Browser remembers their order, selected tab and window placement where Rune
supports it. Only the selected page loads at startup. Other pages load when
you switch to them. Closing a tab removes it from the session, including
when you close the last tab with Cmd/Ctrl+W.

While the window is open, press **Cmd/Ctrl+Shift+T** or choose **Reopen
closed tab** from the browser menu. Repeat to reopen up to 25 eligible
tabs, newest first. Each returns to its previous position with its history,
scroll positions and available drafts. Blank tabs and non-replayable pages
are skipped. The closed-tab list stays in memory. Browser retains associated
draft files until you reopen the tab, it falls off the list, or you quit.

After an unexpected exit, **Restore** brings back the saved tabs alongside
any new work. **Discard** drops the old tabs. You can leave the question
open through another restart. If only one page stops, use **Reload page**.
If the Chromium host exits, **Restart Chromium** reopens the selected page
inside the same Browser window.

Each restored tab keeps its own Back and Forward history, including the
selected entry and each page’s horizontal and vertical scroll position.
Chromium loads only the selected entry. Following a new link after Back
replaces the old Forward branch. Older URL-only sessions upgrade automatically.

The [session file](crates/browser/src/session.rs) is `session.json` in the
profile directory. It stores up to 50 entries per tab, subject to a size
limit. HTTP and HTTPS URLs include query strings and fragments in plain text.
Browser skips embedded credentials, POST entries, extension pages, DevTools
and unsubmitted address edits. Use `--temporary` to skip saving and restore.

Each history entry remembers nested scroll panes and unsent edits to
inputs, text areas, checkboxes, radio buttons and dropdowns. This works
inside embedded frames too, including frames from another origin. Browser
matches each frame by its location in the frame tree and its URL. Frames
with an opaque origin, including sandboxed frames without same-origin
access, are skipped.

Rich-text drafts in `contenteditable` and `designMode` editors keep text,
common formatting, links and images. Browser saves copies of supported
inline and blob raster images. Remote images reload from their HTTP(S)
URLs. Quill, Lexical and Tiptap can also recover their document models
when the page exposes the editor instance. Other editors can opt into
[model recovery](docs/architecture.md#editor-models-and-draft-files).
Browser skips a prefilled editor if its text has changed since editing began.

When you select files in a standard upload control, Browser saves a local
copy of up to 16 files totaling 8 MiB per selection. On recovery the toolbar
shows the receiving origin and offers **Reattach** or **Discard**. The
page gets the files only after you choose Reattach. This makes the files
readable by the site. Browser does not trigger a change event or submit the
form. A normal form reset or submission clears its draft. Folder selections
and upload queues managed entirely by a site are outside this path.

**Drafts, file copies and editor data are unencrypted in your profile.**
Browser skips password and hidden controls, password forms, autocomplete-off
fields and forms, and recognizable payment or verification fields. Filtering
is best effort. Use `--temporary` to browse without capturing drafts.

The page and up to 32 embedded frames share a 48 KiB budget per history
entry, with up to 64 edited controls and 64 pane positions. A single field
can hold up to 32 KiB including formatting and editor state. Image and file
copies have a separate 128 MiB profile budget. Oversized or unavailable
media can be skipped. Sites can override restored values. A sudden exit can
lose changes since the last checkpoint or files still being copied.

## Extensions

Anything you add runs in both Chromium and Firefox tabs. There are three ways to add one.

- Open its page in the Chrome Web Store or Firefox Add-ons, in either
  engine. Press **Add to Browser** or the store's own button.
- Choose **Extensions** from the menu, then **Add from file…**. It takes a
  CRX, XPI, ZIP or an unpacked folder.
- Launch with `BROWSER_DEV_EXTENSIONS` for [development](#extension-development).

Browser lists what the extension can access before it adds it. The
**Extensions** panel turns each one on or off, opens its settings and
removes it with its data. Buttons show the badge for the current tab.
They move into an overflow menu when the window is narrow.

Some limits follow from running two engines.

- Each engine keeps its own copy of an extension's settings.
- An extension sees only the tabs of the engine it runs in. In Firefox each
  tab looks like a separate window.
- An extension fails where an engine lacks an API it needs. For example,
  Firefox has no side panel or offscreen documents.
- Browser does not update extensions. Add one again to get a newer version.
  Its settings stay.

See [how packages are converted](docs/extensions.md#shared-extensions).

## uBlock Origin

The normal build embeds the verified [uBlock Origin 1.78.0](https://github.com/gorhill/uBlock/releases/tag/1.78.0)
packages for Chromium and Firefox. The [build script](crates/browser/build.rs) checks both
[SHA-256 pins](engines/ublock.json) and builds the patched host in a separate
Cargo target directory. The host reuses the local SDK on subsequent builds.
`cargo ublock` is a compatibility alias for the usual launch.

Use the red shield beside the address bar for site controls. Reload after
changing the power switch. Its settings button in the **Extensions** panel
opens the dashboard for filters. The extension can access all sites in that profile and download
filter list updates. Use `--no-ublock` to turn it off for one launch.

`cargo ublock --test` checks blocking, cosmetic filtering, the Rune popup
and dashboard, profile isolation and persistence across restarts. These
tests use temporary directories. See [how startup works](docs/extensions.md#ublock-origin).

## Extension development

Debug builds can also load trusted, unpacked Chrome MV2 and MV3
extensions. Setting `BROWSER_DEV_EXTENSIONS` selects a temporary profile
so development code cannot access your saved browsing data. Set the variable for one
launch. Use the platform path separator for multiple directories. Each path
must have a strict JSON manifest and contain no commas.

```sh
BROWSER_DEV_EXTENSIONS="$PWD/crates/browser/tests/extensions/chromium-mv3" cargo run -p browser
cargo test -p browser chrome_extensions_in_two_tabs -- --ignored
```

The fixture acts only on loopback pages. The test supplies its own local
server, verifies the extension response in two tabs and checks which requests
reach the server. The live suite exercises both manifest versions.

This development path loads code at startup with its requested privileges.
It has no interactive permission review. Keep it limited to code you trust.
Use **Add from file…** to try an unpacked folder in both engines. See the
[extension plan](docs/extensions.md) for the remaining compatibility requirements.

### Compare input latency on macOS

With Helium in Applications, run the [benchmark](scripts/latency/run.py)
from the workspace root. It builds the local host if needed.

```sh
python3 -B scripts/latency/run.py
```

The [background test](scripts/latency/background.py) opens no windows, posts no
system events and requires no screen recording permission. It starts two isolated
headless processes with temporary profiles and private DevTools pipes. The
[launcher](crates/browser/examples/latency_host.rs) uses Browser’s normal Metal
and compositor settings. Both engines load the same [local page](scripts/latency/page.html)
at 1160 × 685 points and 2× scale. After four warmups per input, the driver
interleaves presses, reversing order on alternate rounds. The second pair
reverses launch order. The defaults give 96 measured presses per input per app.

The timer starts at Chromium’s input event and ends at the completion of the
GPU process’s Core Animation commit. The analyzer checks GPU compositing,
the 60 Hz compositor interval, input order, DOM dispatch, paint, draw and a
single commit. It rejects ambiguous runs. Traces and per-event samples are in
`target/latency-*`. Compare the median, nearest-rank p95 and mean within
the same mode. The report also counts pairs where Browser has a lower median
and prints each pair’s difference in launch order. Negative values favor Browser.
Use `--pairs 4` for two launches in each order. This test excludes AppKit,
Rune input handling and screen presentation.

To check the macOS raster patches without opening a window, run
`BROWSER_TEST_RASTER=1 python3 -B -m unittest discover -s scripts -p test_latency.py`.
The test covers direct drawing of rounded fills, reuse of matching GPU
pixels, and fallback to tiled rendering for text, gradients, asymmetric
corners and rotation. It also checks that complex pages raster on workers
and use the expected number of tiles at the test viewport.

The default test alternates between two colors on a fixed layer with rounded
left corners. For a fresh repaint on every press, run
`python3 -B scripts/latency/run.py --vary-shape`. Both headless engines get
a new color and a uniform corner radius on each input. On macOS 14 and
later, Browser can draw this shape directly in the compositor. Both tests
require a DOM event, paint, draw and commit. Compare results within each
workload.

To exercise layout and GPU raster on every press, run both offline workloads.

```sh
python3 -B scripts/latency/run.py --workload dashboard --pairs 8 --count 48
python3 -B scripts/latency/run.py --workload feed --pairs 8 --count 48
```

The [dashboard and feed](scripts/latency/complex.html) test different kinds
of work. The dashboard regenerates nine SVG paths with 729 points in total
and updates their labels. The feed moves an expanded row in a 240-item list
and changes an image and text in a sticky preview. The images are generated
and decoded before timing. The runner checks the revision count, layout,
page paint, preview paint for the feed, and GPU raster for each measured
response. These are warm, local interactions with extensions disabled.
They exclude network, page load and initial image decoding costs.

For a separate end-to-end check, build Browser with `cargo build --locked` and
pass `--foreground`. This opens test windows and uses the terminal’s existing
macOS screen recording and event posting permissions. Keep each window in front
on the same display and leave the keyboard and mouse idle for about two minutes.
The [sampler](scripts/latency/measure.m) times the event post to the first changed
WindowServer display timestamp. It discards images and stops on focus loss.
Hardware switch delay, scanout and panel response are outside both tests.

### Custom Chromium with Manifest V2

The default browser build uses [the MV2 recipe](engines/chromium.json)
and [opt-in patch](engines/patches/chromium/mv2-opt-in.patch). Run from the
workspace root with Git, Python 3.9+ and the [native Chromium build prerequisites](https://chromiumembedded.github.io/cef/master_build_quick_start).
Use a dedicated path without spaces. Budget at least 150 GB for a fresh
build and allow additional room for Cargo, packaging and subsequent builds.
Set `BROWSER_MV2_DIR` to use another volume for the entire build.

```sh
cargo mv2 --check
cargo mv2 -j 8
```

The check bootstraps pinned CEF and depot_tools, verifies the Chromium
version and checks both patch series. On a cache miss the full command syncs Chromium,
patches CEF, runs GN generation, applies the browser patch, builds the
release runtime and stages a minimal SDK. The recipe turns off Chromium’s
debug-only assertions even for local non-official release builds. Rust’s
development profile and Chromium’s production checks stay enabled.
On Apple Silicon, the [builder](scripts/build_cef.py) checks the revision’s
Clang optimization profile against the name and SHA-256 in the recipe. The
first source build fetches the profile from Chromium’s storage bucket and
caches it in the checkout. A profile change invalidates the SDK and can
require a full rebuild. The profiled Apple Silicon build uses
[ThinLTO](engines/patches/chromium/blink-hot-lto.patch) for Blink’s hot
code, including DOM updates, text layout, grid sizing and SVG paths. The
[compositor and Graphite](engines/patches/chromium/render-lto.patch) also
use ThinLTO. These optimizations add work to the CEF link step. V8’s
separately trained builtins stay disabled.

The command verifies the selected SDK, builds a separate debug browser and tests
both manifests on local pages. A graphical desktop is required. Repeat
runs reuse the verified SDK when the pins, patches and builder match.
After a successful build the builder keeps that SDK and the newest other one
(about 600 MB each) and deletes older ones.
Set `BROWSER_PYTHON` to select the interpreter.

On Apple silicon, Chromium 158.0.8127.108 passes the two-tab MV2 and MV3
fixtures, including blocking requests on the first navigation. MV2 uses a
persistent background page and blocking webRequest. MV3 uses a service
worker and static declarativeNetRequest rules. Broader compatibility and the
Linux and Windows builds still need validation.

Launch the custom build with the included local MV2 test extension.

```sh
BROWSER_DEV_EXTENSIONS="$PWD/crates/browser/tests/extensions/chromium-mv2" \
  ./deps/mv2/target/debug/browser
```

Replace the fixture path with a trusted, unpacked MV2 directory. Only an explicit MV2
request adds the compatibility switch. The SDK cache includes a digest of
the patch and the runtime. A failed integrity check stops the build.

## Development

```sh
cargo test --workspace
cargo test --workspace -- --ignored
cargo clippy --workspace --all-targets -- -D warnings
```

Build first. The ignored tests need a graphical session. The certificate
test connects to `https://example.org/` to exercise a real TLS chain. Add
`--skip live_certificate_chain` after `--ignored` to run offline.
The remaining tests use self-contained pages. They verify independent tab painting, favicons, resizing, clicks, teardown and
a Rune pointer event reaching JavaScript in a real renderer.

For UI development, install the Rune CLI at the [UI crate's revision](crates/browser/Cargo.toml)
and Dioxus CLI 0.7.10. Run `cargo dev` to build the native host and start
Rune's watcher. The first development build optimizes Rune's layout,
runtime, paint and window crates. The browser UI stays hot-patchable.
Compatible hot patches reuse the host. A full UI process
restart closes live documents and uses session recovery for saved URLs.
The separate session owner and reconnect protocol in the
[design](docs/architecture.md) are future work.

## Firefox tabs

On Apple silicon macOS, hold or right-click the plus button to choose an
engine. A plain click, or ⌘T, opens a tab in the engine of the current tab.

Hold ⌘T to open the new tab in the other engine. The same menu appears with
that engine highlighted, and letting go of ⌘ picks it. While you hold ⌘, tap T
again to change the choice, or press Escape to keep the current engine.

To move a page across, right-click its tab and choose **Open copy in Firefox**
or **Open copy in Chromium**. Both engines share cookies, local storage and IndexedDB, so
most sites stay signed in. To stop sharing, use **Settings**, or the page
information panel for one site. See [what is shared](docs/firefox-runtime.md#shared-site-data)
for the limits.

Every tab shows its engine, a blue ring for Chromium or an orange flame for
Firefox. The toolbar names the engine of the current tab. Links open in the
engine of the page they are on. Command-click or middle-click opens a link in
a background tab.

```sh
cargo run -- --firefox https://example.org
cargo run -- --temporary --firefox https://example.org
```

Use **⌘⌥I** for Firefox’s docked Toolbox and **⌘⌥J** for its Console.
Find, reload, Back and Forward operate inside Firefox. Reopening a tab
or restoring a session preserves its engine and eligible URL. Firefox has
its own directory inside the Browser profile. Your installed Firefox
and its profiles are independent.

The first build uses curl and unzip to stage a SHA-256 verified Firefox
archive in `deps/firefox` (about 113 MiB to download and 300 MiB unpacked).
The Firefox process starts on first use. Chromium is still required.
Firefox uses WebRender and a native Core Animation layer by default.
The page and docked Toolbox share that layer. Set `BROWSER_RENDER_TRACE=1`
in a debug build to log attachment. For troubleshooting, launch with
`BROWSER_PAGE_LAYER=0` to use the JPEG fallback for Firefox. That switch
also disables Chromium’s native layer path.

Certificate details, download
handling, pop-out DevTools and full document recovery are still Chromium-only. See [Firefox runtime](docs/firefox-runtime.md) for the
transport, test command and known issues.

## Current scope

- The tested target is macOS on Apple silicon. Linux and Windows builds,
  sandbox packaging and desktop input still require validation. In particular,
  Windows needs the CEF sandbox bootstrap integration.
- The first pass uses basic keyboard and pointer
  forwarding and limits each Chromium viewport dimension to 8192 physical pixels. Popup
  windows, full IME, accessible page trees, complete DevTools
  validation and release packaging remain open.
- A clean build compiles patched Chromium locally. Signed prebuilt
  distribution and updates remain future work.
- [Widevine investigation](docs/widevine.md) covers Helium's consent model,
  component delivery, platform differences and what still needs validation.
