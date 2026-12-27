# Browser product specification

**Status** · Draft · 20 December 2026

Build a desktop browser with native Rune window chrome and a rendering engine
chosen independently for each tab. Start with Chromium on macOS, Linux and
Windows. Add Servo, WebKit and Firefox's Gecko behind the same controls.
Every supported engine must ship with full page DevTools. Require full
Chrome extension support on Chromium and Firefox WebExtensions support on
Gecko, including Manifest V2 and V3 in each ecosystem.

The defining test is to open the same URL in two engines, pause JavaScript
in one tab, edit the Rune toolbar, then continue debugging without reloading
either page.

This document defines the required behavior and release criteria. See the
[architecture](architecture.md) for process boundaries and protocols, the
[README](../README.md) for commands that work today, and the
[Widevine investigation](widevine.md) for protected media.

## Current baseline

The prototype runs a Rust [Rune UI](../crates/browser/src/view.rs) and a
separate [Chromium Embedded Framework host](../crates/chromium/src/main.rs).
It supports multiple Chromium pages, navigation, basic input and per-tab
DevTools. Each inspector opens below its page in a resizable pane and can
move into a separate Rune window and back without restarting the session.
On macOS, [Metal and IOSurface](architecture.md#rendering) carry page,
inspector and extension popup frames at the window's display scale. Byte
transfer remains available for fallback and other platforms. The default build applies the
[pinned Chromium and CEF patches](../engines/chromium.json) and loads
[uBlock Origin](extensions.md#ublock-origin) with a per-tab toolbar popup
and dashboard. The [local extension tests](extensions.md#what-works-today)
cover MV2 and MV3, including request blocking on the first navigation.

The sliders beside the address open the [certificate viewer](../crates/browser/src/view/certificates.rs).
For HTTPS, the [host](../crates/chromium/src/certificates.rs) reads the site
certificate and issuers from Chromium's current navigation entry. Rune
displays the path from the highest available issuer down to the site and
exports it as PEM starting with the site certificate. The viewer makes no
additional connection and does not add missing roots. A tab switch or
navigation dismisses it. Replies must match the tab, request and loaded URL.

The [profile manager](../crates/browser/src/profile.rs) reopens the default
profile or a named profile selected with `--profile NAME`. Each owns its
Chromium state, uBlock settings, bookmarks and bookmarks-bar preference.
The [session manager](../crates/browser/src/session.rs) restores the main
window placement where supported, tab order, selected tab and eligible URLs.
Background tabs wait until selected. An unclean exit offers Restore and
Discard before revisiting the affected pages. A stopped renderer can be
reloaded individually, and a stopped host can be restarted in the window.
Recovery restores each tab’s native Back and Forward list, selected entry
and scroll positions for both the document and nested panes. Restored
entries load on demand. Each entry can recover standard form controls and
rich-text drafts in the main page and nested frames. Include common text
formatting and HTTP(S) links. Match each frame’s committed URL, origin
and frame tree position. Skip opaque origins and avoid overwriting changed
editor text. Recover supported image data and editor document models.
Keep upload copies local until the user chooses Reattach for the receiving
origin. Discard removes the saved selection. Browser stores drafts and
file copies unencrypted. It skips POST entries, password controls,
recognizable payment fields and controls that disable autocomplete.
Use `--temporary` for disposable storage without draft capture or a
session file and `--no-ublock` to disable filtering for one launch.

On Apple silicon macOS, [experimental Firefox tabs](firefox-runtime.md)
can run alongside Chromium. Users can open a new Firefox tab or copy an
eligible URL into the other engine. Firefox exports a WebRender layer to
Rune with its docked Toolbox. Headless runs retain a JPEG fallback. The engine and current URL survive
session restore. The richer recovery, extension and certificate features
above currently apply to Chromium.

Apple silicon is the only validated target so far. A full UI restart closes
the hosts. Packaged installs, broader extension compatibility, native Gecko
surfaces on other platforms, in-place engine switching, complete DevTools validation, signed
prebuilt distribution and protected playback remain open. The requirements below describe the target product.

## 1. Browse in one window

Rune owns the window, tab strip, address bar, navigation controls, engine
picker, permission prompts, error pages and DevTools docking. Page content
occupies a separate surface. A website cannot draw over trusted controls
or supply its own security indicators.

Use a compact light layout with a white background, rounded gray active tab
and address field, and a hairline above the page. At default scale the tab
strip shares 32 points with the platform window controls. The navigation
row takes 29 points and the optional bookmarks bar takes 33. Leave room
to drag the window. Fade long titles, keep the selected tab on screen and
make overflow reachable through menus. Show site icons on tabs and saved
pages. The star always acts on the committed URL.

- Open, close, select, reorder and move tabs between windows. Preserve each
  tab's page, address draft, engine choice and inspector when moving it.
- Support back, forward, reload, stop and address entry. Keep the editable
  address draft separate from the committed URL. Escape restores the latter.
- Show loading, navigation failure, engine failure and recovery actions on
  the affected tab. Keep the rest of the window responsive.
- Support keyboard navigation, text composition, clipboard, scrolling,
  pointer capture, drag and drop, popups, fullscreen and screen readers.
  Keep input and inspector highlights aligned during resize and DPI changes.

## 2. Choose an engine per tab

Offer **Auto** and each installed, compatible engine in the address bar and
tab context menu. Show the active engine and the reason for the choice.
A background tab's menu always acts on the tab that opened it.

| Tab | Destination | Preference | Active engine | Reason |
| --- | --- | --- | --- | --- |
| 1 | docs.example.org | Auto | WebKit | Saved site rule |
| 2 | docs.example.org | Servo | Servo | Explicit tab choice |
| 3 | mail.example.org | Auto | Chromium | Profile default |

### Routing rules

1. A manual choice pins the tab across sites. Returning to Auto removes
   the pin. Changing a tab never creates a site rule implicitly.
2. In Auto, use an exact normalized hostname match, then the profile default.
   The initial default is Chromium. **Always use this engine for this site**
   saves a rule for future eligible navigations.
3. Resolve before the first request for an independent top-level navigation.
   New independent tabs start in Auto. A link can change engines only if the
   current engine can cancel it before dispatch and establish a safe GET.
4. Keep redirects, form submissions, script navigations, subframes, resources
   and opener-dependent popups with the initiating engine. Reload, history
   traversal, focus and UI reconnection reuse the current engine.
5. If the selected engine is unavailable, explain why and offer an explicit
   alternative. Never download another engine or send it the URL silently.

### Switching an open page

**Open in another engine** creates a second pinned tab and preserves the
original. **Switch this tab** keeps the tab ID and loads a new document.
Choosing the running engine changes only the preference.

For replacement, warn about unsaved work and honor a page's close veto.
Only reopen an eligible HTTP(S) GET. Never copy a POST body, authorization
header, file grant or privileged URL across engines. If eligibility is
unknown, offer a blank tab or a fresh user-entered navigation.

Keep the original page usable until the candidate commits and produces a
frame for that document. Change the surface, input destination, address,
security indicators, engine label and inspector together. Cancellation,
timeout or failure preserves the old page and preference. A newer navigation
or engine choice supersedes the pending switch. Discard late results.

The new page starts with the site's shared cookies, local storage and
IndexedDB, and with the target engine's history stack. Forms, JavaScript
state, session storage and sockets do not migrate.
Bookmarks and the visit log belong to the browser.

## 3. Inspect any tab

F12, Ctrl+Shift+I, Cmd+Option+I and **Inspect Element** open the selected
page's native tools. Dock below the page by default. Allow resizing the pane,
moving it left or right and detaching it into a window. A detached inspector stays with its original tab. Two tabs at
the same URL must be independently debuggable.

| Engine | Required integration |
| --- | --- |
| Chromium | Chromium DevTools matched to the CEF runtime |
| Servo | Compatible Firefox Toolbox and Servo debugging backend, packaged even in a Servo-only build |
| WebKit | Web Inspector matched to each platform's WebKit build |
| Gecko | Firefox Toolbox with page, frame and worker targets |

Preserve specialized native panels. Require working DOM and CSS editing,
console evaluation, breakpoints and stepping, source maps, network and
WebSocket inspection, storage and service workers, performance traces, heap
snapshots, accessibility inspection and responsive emulation. Validate real
measurements using the [panel tests](architecture.md#full-feature-acceptance-tests).
An engine with missing or simulated results remains experimental on that OS.

Keep debugging private to the authorized toolbox and its page. A page
navigation follows the new document. An engine switch creates a fresh
debugging session in the same dock. Closing the tab revokes the session.

## 4. Edit the browser without losing live pages

`cargo dev` runs the development loop. The session owner keeps live engine
hosts independent of the Rune process. Reconnecting a UI requests a fresh
frame and session snapshot without navigating. Only one UI may send input.

| Change | Required behavior |
| --- | --- |
| Theme, asset or compatible Rune edit | Update the existing window and keep all pages and tools alive. |
| Structural UI change or platform requiring a UI restart | Replace the UI and restore selection, geometry, drafts and inspector docking. Preserve the live documents, sockets, debugger pauses and recordings. |
| Native adapter, engine revision or patch | Build and validate first. Restart only hosts using the affected build. Warn before losing unsaved work and restore eligible pages. |
| Failed build or incompatible candidate | Keep the working version running and show the failed step. |
| Breaking session protocol change | Explain the required restart and restore durable session metadata. |

## 5. Build from a clean checkout

Use a Rust workspace and one default command, `cargo build`. Chromium is the
default package. Permit an explicit engine subset without compiling unrelated
engines. Keep native build tools behind per-engine recipes. Zig is optional.

1. Read committed manifests with immutable upstream revisions, dependency
   pins, ordered patch series, port, build flags, toolchain and SDK versions.
   Only an explicit update operation may change the pins.
2. Match an artifact to the complete recipe, including patch bytes, target,
   adapter, protocol and DevTools revisions. Reuse a verified local result
   or fetch a matching signed prebuilt. Reject signature, digest or target
   mismatches. A failed integrity check must stop the build.
3. On a genuine cache miss, check prerequisites and space, fetch the pinned
   sources into ignored `deps/`, verify each checkout, apply patches in
   order and invoke the upstream build. Report the failed patch and revision
   on drift. Preserve the last working runtime.
4. Publish completed packages atomically. Concurrent builds must not corrupt
   the cache. A warm build works offline with dependencies present. A Rune
   edit triggers no engine download or native rebuild.
5. Produce a runnable development layout. A separate `cargo bundle --release`
   step packages the selected runtimes, helpers, DevTools, resources and
   notices. The installed application must run without the source tree,
   Cargo or an artifact service.

## 6. Protect profiles and permissions

- Isolate website data by profile and private session. Share it between the
  engines in one window by default, with a global and a per-site opt-out.
  Never log a cookie or stored value. Restore ordinary
  tabs with their last committed engine and preference. Private sessions leave
  no saved tabs, inspector logs or persistent grants.
- Preserve upstream sandboxing. Bind permissions to the requesting origin,
  top-level origin, document and tab generation. Cancel stale prompts on
  navigation, engine replacement or close.
- Use app-owned directories and one writer per profile. Keep test runs and
  arbitrary developer extensions in temporary profiles. Never prompt for
  Chrome Safe Storage or read another browser's profile.
- Keep Widevine disabled until an authorized component delivery and signing
  path and protected presentation are validated. Require installation consent
  and separate site permission. Private tabs cannot initiate installation.
  Revocation cancels pending work. Never change engines to retry protected
  playback without user action.

## 7. Run Chrome and Firefox extensions

Install unmodified extensions once per profile and ecosystem. Keep the
native extension runtimes in the engine hosts. Support Chrome Web Store
and Firefox Add-ons distribution where available, signed CRX3 and XPI
files, and explicit developer loading. Preserve native permissions,
background lifetimes, storage, request filtering and update semantics.

- Rune owns the extension manager, pinned toolbar actions, badges, menus
  and consent prompts. Render popup, options, sidebar and DevTools documents
  in their owning engine. Preserve live extension state across Rune edits.
- Show which extensions can run in the selected tab. Before routing away
  from an engine, disclose lost protection. Never switch engines implicitly
  to run an extension. Revoke temporary grants and old page connections
  when a switch commits. Isolate private sessions and other engines.
- Require working MV2 background pages and blocking web requests as well
  as MV3 rules and native background execution. Keep Chromium MV2 as a
  maintained patch on current security releases.
- Verify each combination against the [extension compatibility gates](extensions.md).
  Loading a manifest alone cannot establish compatibility.

## Milestones and acceptance

Run every milestone on Apple silicon macOS, x86-64 Linux with X11 and Wayland,
and x86-64 Windows with MSVC. Record results per engine, OS and build ID.

| Milestone | Evidence required to pass |
| --- | --- |
| M1 · Chromium desktop | Build, launch and cleanly exit on all three systems. Render two local pages with distinct colors. Resize, send input through Rune, close one tab and verify the other keeps its document. Confirm no personal Keychain prompt. |
| M2 · Live UI and debugging | Type into a form, open a WebSocket and pause a second tab in DevTools. Patch the toolbar and replace the UI process. Verify unchanged document IDs, form value, socket and debugger pause. Count exactly one initial document request per tab. |
| M3 · Reproducible builds | Compare a verified prebuilt with a forced source build containing an observable test patch. Exercise offline reuse, concurrent builds, patch drift, tampering and rollback. Confirm a clean working tree. |
| M4 · Second engine | Run Chromium and Servo side by side. Exercise pins, site rules, unavailable targets, redirects, failed switches and rapid choices. Assert zero duplicated form submissions. Change a Servo patch and verify Chromium stays live. |
| M5 · WebKit and Gecko | Pass the same navigation, isolation, input, accessibility, live reload and DevTools tests for each port. Demonstrate independent inspectors on identical URLs. |
| E1 · Chromium extensions | Exercise Chrome MV3 on the first Chromium build. Pass the full Chrome MV2 and MV3 gates on the patched runtime, with store and local installation paths tested separately. |
| E2 · Firefox extensions | Run signed Firefox MV2 and MV3 packages on Gecko. Pass the full Firefox gates and cross-engine isolation tests alongside Chromium. |

Before distributing any engine on a platform, test a signed, relocated
installation on a clean machine. Verify sandboxed helpers, crash recovery,
GPU fallback, inspector availability offline, profile upgrades and a signed
engine update. Track protected playback separately from ordinary browsing.
