# Protected playback in Chromium

The prototype uses a disposable Chromium profile with component updates disabled.
It ships no Widevine Content Decryption Module (CDM), contacts no Helium update
service and makes no streaming compatibility claims. Chrome Safe Storage is
unrelated to CDM provisioning. The macOS development host uses Chromium's mock
Keychain to avoid requesting access to the user's Chrome Safe Storage entry.
Keep this mode limited to disposable development data.

## What the Helium checkout does

This is a source review of [imputnet/helium at 033c8acf](https://github.com/imputnet/helium/tree/033c8acf26789fec4443503d93c0831876b34a7e),
Chromium 159.0.8154.58. It does not establish what any particular distributed
binary or streaming provider currently supports.

1. **Build support.** [flags.gn](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/flags.gn)
   enables Widevine support and selects the Chrome FFmpeg codec configuration.
   The CDM arrives separately at runtime. Codec availability, CDM installation,
   host verification and successful provider playback are separate checks.
2. **Discovery.** The [consent patch](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/patches/helium/core/drm-consent.patch)
   intercepts a document's encrypted media request. The browser filters the
   available key systems and checks permission again when creating a CDM.
   An unapproved document sees Widevine as unavailable.
3. **Permission.** A global protected-content switch controls encrypted media.
   [Site policy](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/chromium/chrome/browser/media/helium_widevine.cc)
   also checks the active document, trustworthy ancestor origins, encrypted
   media Permissions Policy and content settings for requesting and top-level
   origins. Installation consent is stored separately from site playback grants.
   The [document prompt](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/chromium/chrome/browser/media/helium_widevine_permission.cc)
   cannot install, activate or record consent in private or guest windows.
4. **Delivery.** The [component updater patch](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/patches/helium/core/component-updates.patch)
   routes requests through Helium services and allowlists the CDM. The
   [installer](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/chromium/chrome/browser/component_updater/helium_widevine_install.cc)
   registers only with consent, coalesces simultaneous requests and starts a
   foreground component update on demand. The install belongs to the browser.
   The permission prompt belongs to its initiating document.
5. **Activation.** macOS and Windows register the component, usually followed
   by a page reload. Linux writes a startup hint and requests a relaunch.
   A replaced CDM may also require relaunch elsewhere. Turning off protected
   content revokes consent, cancels pending work, unregisters the component
   and schedules cleanup. Stale callbacks cannot undo the revocation.
6. **Distribution.** The [patch series](https://github.com/imputnet/helium/blob/033c8acf26789fec4443503d93c0831876b34a7e/patches/series)
   includes host verification integration and macOS helper signing work. A
   local GN build alone cannot demonstrate host verification, production
   signing, distribution rights or a particular playback resolution.

## Decision for this browser

- Keep DRM opt-in. Do not redistribute CDM binaries, reuse another browser's
  installed CDM or consume Helium's infrastructure. Confirm the authorized
  distribution, update, host verification and signing path with Google.
  [Google's Widevine overview](https://developers.google.com/widevine/drm/overview)
  specifies a license agreement for Widevine products and services.
- Audit the pinned CEF branch for component registration and permission hooks
  before promising support. Helium patches Chromium's browser layer directly.
  Budget a reviewed CEF source build if the embedder APIs cannot enforce the
  checks. Write the integration independently and review licensing before
  reusing any Helium code.
- Put consent UI in Rune and enforcement in the Chromium browser process.
  Bind a prompt to the tab, engine generation, document and requesting origin.
  Cancel it on navigation, tab close or an engine change. Never replay a
  media request in a different engine automatically. Keep CDM updates separate
  from the Cargo dependency cache and source patch pipeline.
- Test cancellation, denied and revoked permissions, concurrent requests,
  private windows, restart behavior and origin isolation with a fake installer
  first. Use authorized test media for actual license and playback validation.
  Verify protected presentation on all platforms. The macOS Metal path
  copies into an ordinary IOSurface. The fallback sends BGRA bytes through
  a pipe. A provider requiring a protected surface may need a different
  compositor path. If unavailable, report playback as unsupported.
