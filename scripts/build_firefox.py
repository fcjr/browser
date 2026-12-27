"""Stage an isolated, pinned Firefox runtime. Never modify installed Firefox."""
import hashlib
import json
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ENGINE = ROOT / "engines/firefox"
CACHE = ROOT / "deps/firefox"
ENTRY = "chrome/juggler/content/components/Juggler.js"


def digest(file):
    h = hashlib.sha256()
    with file.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def replace_once(data, before, after):
    if data.count(before) != 1:
        raise ValueError(f"Firefox patch does not match {before!r}")
    return data.replace(before, after)


def patch(resources):
    # Replace automation prefs wholesale. Keep the original native libraries,
    # pipe and frame service, but replace the general remote-control dispatcher.
    shutil.copyfile(ENGINE / "browser.cfg", resources / "playwright.cfg")
    omni = resources / "omni.ja"
    output = omni.with_suffix(".new")
    with zipfile.ZipFile(omni) as src, zipfile.ZipFile(output, "w") as dst:
        original = src.read(ENTRY).decode()
        start = original.index("        const loadStyleSheet =")
        end = original.index("        break;", original.index("Juggler listening", start))
        patched = original[:start] + "        startRune(targetRegistry);\n" + original[end:]
        agent = (ROOT / "engines/site-data.js").read_text()
        patched += "\nconst SITE_DATA_AGENT = " + json.dumps(agent) + ";\n"
        patched += (ENGINE / "site-data.js").read_text()
        patched += "\n" + (ENGINE / "extensions.js").read_text()
        patched += "\n" + (ENGINE / "host.js").read_text()
        for info in src.infolist():
            data = patched.encode() if info.filename == ENTRY else src.read(info)
            if info.filename == "chrome/juggler/content/TargetRegistry.js":
                # The native video encoder takes crop dimensions in device pixels.
                before = b"viewport.width, viewport.height, devicePixelRatio * rect.top"
                data = replace_once(data, before, b"width, height, devicePixelRatio * rect.top")
            elif info.filename == "chrome/juggler/content/content/main.js":
                # Let Gecko suspend hidden tabs. Juggler normally forces every
                # document active even after the parent disables its docShell.
                data = replace_once(data, b"docShell.forceActiveState = true;", b"")
            elif info.filename == "chrome/juggler/content/content/JugglerFrameChild.jsm":
                # The Toolbox lives in the parent. Loading the content actor's
                # global scripts there redefines the parent's SimpleChannel.
                init = b"const { initialize } = ChromeUtils.importESModule('chrome://juggler/content/content/main.js');"
                data = replace_once(data, init, b"")
                data = replace_once(data, b"  actorCreated() {", b"""  actorCreated() {
    if (Services.appinfo.processType === Ci.nsIXULRuntime.PROCESS_TYPE_DEFAULT)
      return;
    """ + init)
            elif info.filename == "modules/addons/AddonSettings.sys.mjs":
                # Converted Chromium extensions have no signature from Mozilla.
                data = replace_once(data, b"if (AppConstants.MOZ_REQUIRE_SIGNING && !Cu.isInAutomation) {", b"if (false) {")
            elif info.filename == "chrome/juggler/content/Helper.js":
                # On remoteness changes Gecko can detach the progress listener
                # first. Continue disposing the rest of the old frame's hooks.
                data = replace_once(data, b"return () => progress.removeProgressListener(listener);", b"""
    return () => {
      try {
        progress.removeProgressListener(listener);
      } catch (error) {
        if (error.result !== Components.results.NS_ERROR_FAILURE)
          throw error;
      }
    };""")
            dst.writestr(info, data)
    output.replace(omni)


def build():
    manifest = json.loads((ENGINE / "runtime.json").read_text())
    target = f"{sys.platform}-{platform.machine()}"
    spec = manifest["archives"][target]
    revision = manifest["revision"]
    inputs = [Path(__file__), ENGINE / "runtime.json", ENGINE / "browser.cfg", ENGINE / "host.js", ENGINE / "layer.m",
              ENGINE / "extensions.js", ENGINE / "site-data.js", ROOT / "engines/site-data.js"]
    fingerprint = hashlib.sha256("".join(map(digest, inputs)).encode()).hexdigest()
    dest = CACHE / f"{target}-{revision}-{fingerprint[:16]}"
    binary = dest / spec["binary"]
    if binary.is_file():
        return binary
    CACHE.mkdir(parents=True, exist_ok=True)
    archive = CACHE / f"{target}-{revision}.zip"
    with tempfile.TemporaryDirectory(dir=CACHE) as tmp:
        stage = Path(tmp) / "stage"
        if not archive.exists() or digest(archive) != spec["sha256"]:
            url = f"https://cdn.playwright.dev/dbazure/download/playwright/builds/firefox/{revision}/{spec['file']}"
            download = Path(tmp) / "download"
            subprocess.run(["curl", "-fsSL", "--retry", "2", "-o", download, url], check=True)
            if digest(download) != spec["sha256"]:
                raise ValueError("Firefox archive SHA-256 mismatch")
            download.replace(archive)
        subprocess.run(["unzip", "-q", archive, "-d", stage], check=True)
        resources = stage / spec["resources"]
        patch(resources)
        plist = resources.parent / "Info.plist"
        info = plistlib.loads(plist.read_bytes())
        info["LSUIElement"] = True
        plist.write_bytes(plistlib.dumps(info))
        subprocess.run(["xcrun", "clang", "-dynamiclib", "-arch", "arm64", "-fobjc-arc", "-O2",
                        "-framework", "AppKit", "-framework", "QuartzCore",
                        ENGINE / "layer.m", "-o", resources.parent / "MacOS/librune.dylib"], check=True)
        try:
            stage.rename(dest)
        except OSError:
            if not binary.is_file():
                raise
    return binary


if __name__ == "__main__":
    print(build())
