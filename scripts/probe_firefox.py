#!/usr/bin/env python3
"""Headless probe of an installed Firefox, in a throwaway home and profile.

Checks which behaviors a Gecko host could inherit: independent tabs, trusted
input, storage partitions, pixels, WebExtensions and one Toolbox per tab. It
does not test embedding, GPU frame export or IME. It uses loopback test pages and routes external HTTP(S) through a closed proxy port.

    python3 -B scripts/probe_firefox.py [--firefox PATH] [--json]
"""
import argparse
import base64
import collections
import contextlib
import http.server
import json
import os
import re
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from pathlib import Path

PREFS = {
    "app.normandy.enabled": False,
    "app.update.disabledForTesting": True,
    "browser.aboutwelcome.enabled": False,
    "browser.safebrowsing.malware.enabled": False,
    "browser.safebrowsing.phishing.enabled": False,
    "browser.shell.checkDefaultBrowser": False,
    "browser.startup.homepage_override.mstone": "ignore",
    "browser.startup.page": 0,
    "datareporting.healthreport.uploadEnabled": False,
    "datareporting.policy.dataSubmissionEnabled": False,
    "media.gmp-manager.updateEnabled": False,
    "network.captive-portal-service.enabled": False,
    "network.connectivity-service.enabled": False,
    # Port 9 refuses connections. Loopback addresses bypass the proxy.
    "network.proxy.type": 1,
    "network.proxy.http": "127.0.0.1",
    "network.proxy.http_port": 9,
    "network.proxy.ssl": "127.0.0.1",
    "network.proxy.ssl_port": 9,
    "network.trr.mode": 5,
    "toolkit.telemetry.enabled": False,
    "toolkit.telemetry.unified": False,
}

PAGE = """<!doctype html><title>probe</title>
<style>html{background:rgb(20,120,220)}html.on{background:rgb(220,60,20)}
input,button{position:absolute;left:40px;width:200px;height:40px}
input{top:40px}button{top:120px}</style>
<input id=field><button id=go>go</button><script>
window.nonce = crypto.randomUUID(); window.trusted = [];
go.onclick = e => { trusted.push(e.isTrusted); document.documentElement.classList.toggle('on') };
field.onkeydown = e => trusted.push(e.isTrusted);
</script>"""

BLOCKER = {
    "manifest_version": 2, "name": "probe blocker", "version": "1",
    "browser_specific_settings": {"gecko": {"id": "blocker@probe.invalid"}},
    "permissions": ["webRequest", "webRequestBlocking", "http://127.0.0.1/*"],
    "background": {"scripts": ["background.js"]},
}
BLOCKER_JS = """browser.webRequest.onBeforeRequest.addListener(
  () => ({cancel: true}), {urls: ['http://127.0.0.1/blocked*']}, ['blocking']);"""
MARKER = {
    "manifest_version": 3, "name": "probe marker", "version": "1",
    "browser_specific_settings": {"gecko": {"id": "marker@probe.invalid"}},
    "host_permissions": ["http://127.0.0.1/*"],
    "background": {"scripts": ["background.js"]},
    "content_scripts": [{"matches": ["http://127.0.0.1/*"], "js": ["content.js"]}],
}
MARKER_BG = "browser.runtime.onMessage.addListener((m, s) => Promise.resolve(s.tab.id));"
MARKER_JS = """browser.runtime.sendMessage('hi').then(id =>
  document.documentElement.dataset.nativeTab = id);"""

TOOLBOX_JS = """async () => {
  const { require } = ChromeUtils.importESModule(
    'resource://devtools/shared/loader/Loader.sys.mjs');
  const { gDevTools } = require('devtools/client/framework/devtools');
  const tabs = gBrowser.tabs.filter(t => t.linkedBrowser.currentURI.spec.endsWith('/page'));
  const out = [];
  for (const tab of tabs) {
    const box = await gDevTools.showToolboxForTab(tab, { toolId: 'webconsole' });
    const { result } = await box.commands.scriptCommand.execute('window.nonce');
    out.push([result, box.target.browsingContextID === tab.linkedBrowser.browsingContext.id]);
  }
  const open = tabs.filter(t => gDevTools.getToolboxForTab(t)).length;
  for (const tab of tabs) await gDevTools.closeToolboxForTab(tab);
  return JSON.stringify({ out, open });
}"""


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        self.hits = collections.Counter()
        super().__init__(("127.0.0.1", 0), Handler)


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.hits[self.path] += 1
        body = PAGE.encode() if self.path == "/page" else b"ok"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class BiDi:
    """Just enough WebSocket and WebDriver BiDi for one synchronous client."""

    def __init__(self, port, timeout):
        self.sock = socket.create_connection(("127.0.0.1", port), timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((
            f"GET /session HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\n"
            f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode())
        self.stream = self.sock.makefile("rb")
        status = self.stream.readline()
        if b" 101 " not in status:
            raise RuntimeError(f"WebSocket upgrade failed: {status!r}")
        while self.stream.readline() not in (b"\r\n", b""):
            pass
        self.serial = 0

    def frame(self, opcode, data):
        size = len(data)
        head = bytes([0x80 | opcode])
        if size < 126:
            head += bytes([0x80 | size])
        elif size < 65536:
            head += bytes([0xFE]) + struct.pack(">H", size)
        else:
            head += bytes([0xFF]) + struct.pack(">Q", size)
        mask = os.urandom(4)
        self.sock.sendall(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def exactly(self, size):
        data = self.stream.read(size)
        if len(data) != size:
            raise EOFError("Firefox closed the connection")
        return data

    def message(self):
        parts = []
        while True:
            first, second = self.exactly(2)
            size = second & 127
            if size == 126:
                size = struct.unpack(">H", self.exactly(2))[0]
            elif size == 127:
                size = struct.unpack(">Q", self.exactly(8))[0]
            data = self.exactly(size)
            opcode = first & 15
            if opcode == 8:
                raise EOFError("Firefox closed the session")
            if opcode == 9:
                self.frame(10, data)
            elif opcode in (0, 1):
                parts.append(data)
                if first & 0x80:
                    return json.loads(b"".join(parts))

    def call(self, method, **params):
        self.serial += 1
        self.frame(1, json.dumps(
            {"id": self.serial, "method": method, "params": params}).encode())
        while True:
            reply = self.message()
            if reply.get("id") == self.serial:
                if reply["type"] == "error":
                    raise RuntimeError(f"{method}: {reply['error']}: {reply['message']}")
                return reply["result"]

    def run(self, context, function):
        reply = self.call("script.callFunction", functionDeclaration=function,
                          awaitPromise=True, target={"context": context})
        if reply["type"] != "success":
            raise RuntimeError(reply["exceptionDetails"]["text"])
        return reply["result"].get("value")

    def open(self, url, **options):
        tab = self.call("browsingContext.create", type="tab", **options)["context"]
        self.call("browsingContext.navigate", context=tab, url=url, wait="complete")
        return tab

    def shot(self, tab):
        """Return width, height and the top-left pixel."""
        png = base64.b64decode(self.call("browsingContext.captureScreenshot", context=tab)["data"])
        width, height = struct.unpack(">II", png[16:24])
        data, at = b"", 8
        while at < len(png):
            size = struct.unpack(">I", png[at:at + 4])[0]
            if png[at + 4:at + 8] == b"IDAT":
                data += png[at + 8:at + 8 + size]
            at += size + 12
        # Every PNG filter predicts zero for the first pixel of the first row.
        return width, height, tuple(zlib.decompress(data)[1:4])


def click(x, y):
    return {"type": "pointer", "id": "mouse", "actions": [
        {"type": "pointerMove", "x": x, "y": y},
        {"type": "pointerDown", "button": 0}, {"type": "pointerUp", "button": 0}]}


def typing(text):
    return {"type": "key", "id": "keys", "actions": [
        {"type": kind, "value": c} for c in text for kind in ("keyDown", "keyUp")]}


def until(check, seconds=5):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = check()
        if value:
            return value
        time.sleep(0.05)
    return None


def extension(root, name, manifest, **files):
    path = root / name
    path.mkdir()
    (path / "manifest.json").write_text(json.dumps(manifest))
    for stem, text in files.items():
        (path / f"{stem}.js").write_text(text)
    return {"type": "path", "path": str(path)}


def probe(bidi, server, root, profile):
    checks = collections.OrderedDict()
    notes = {}
    base = f"http://127.0.0.1:{server.server_port}"
    caps = bidi.call("session.new", capabilities={})["capabilities"]
    notes["browser"] = f"{caps['browserName']} {caps['browserVersion']} {caps.get('moz:buildID')}"
    checks["isolated_profile"] = os.path.realpath(caps["moz:profile"]) == str(profile)

    one, two = bidi.open(base + "/page"), bidi.open(base + "/page")
    nonces = [bidi.run(t, "() => window.nonce") for t in (one, two)]
    checks["identical_urls_have_separate_documents"] = (
        nonces[0] != nonces[1] and server.hits["/page"] == 2)

    bidi.call("browsingContext.setViewport", context=one,
              viewport={"width": 640, "height": 400}, devicePixelRatio=2)
    before = bidi.shot(one)
    bidi.call("input.performActions", context=one, actions=[click(80, 60)])
    bidi.call("input.performActions", context=one, actions=[typing("gecko")])
    bidi.call("input.performActions", context=one, actions=[click(80, 140)])
    after = bidi.shot(one)
    checks["viewport_and_scale_reach_pixels"] = before == (1280, 800, (20, 120, 220))
    checks["input_changes_pixels"] = after == (1280, 800, (220, 60, 20))
    checks["input_is_trusted_and_scoped_to_tab"] = (
        bidi.run(one, "() => field.value + trusted.every(Boolean) + trusted.length")
        == "geckotrue6" and bidi.run(two, "() => field.value + trusted.length") == "0")
    checks["document_survives_resize_and_input"] = (
        bidi.run(one, "() => window.nonce") == nonces[0] and server.hits["/page"] == 2)

    times = []
    for _ in range(12):
        start = time.perf_counter()
        bidi.shot(one)
        times.append((time.perf_counter() - start) * 1000)
    notes["screenshot_1280x800_median_ms"] = round(statistics.median(times), 1)

    toolbox = None
    chrome = bidi.call("browsingContext.getTree", **{"moz:scope": "chrome"})["contexts"]
    for window in chrome:
        if window["url"].endswith("browser.xhtml"):
            toolbox = json.loads(bidi.run(window["context"], TOOLBOX_JS))
    checks["two_toolboxes_bind_to_their_own_tab"] = bool(toolbox) and (
        toolbox["open"] == 2 and sorted(toolbox["out"]) == sorted([n, True] for n in nonces))
    checks["document_survives_toolbox"] = bidi.run(one, "() => window.nonce") == nonces[0]

    user = bidi.call("browser.createUserContext")["userContext"]
    other = bidi.open(base + "/page", userContext=user)
    bidi.run(one, "() => { document.cookie = 'a=1'; localStorage.a = 1 }")
    stored = "() => document.cookie + '|' + (localStorage.a || '')"
    checks["user_contexts_partition_storage"] = (
        [bidi.run(t, stored) for t in (one, two, other)] == ["a=1|1", "a=1|1", "|"])

    fetches = f"""() => Promise.all(['/allowed', '/blocked'].map(p =>
        fetch('{base}' + p).then(() => 1, () => 0))).then(r => r.join(''))"""
    control = bidi.run(one, fetches)
    seen = server.hits["/blocked"]
    bidi.call("webExtension.install", extensionData=extension(
        root, "mv2", BLOCKER, background=BLOCKER_JS))
    blocked = until(lambda: bidi.run(one, fetches) == "10")
    settled = server.hits["/blocked"]
    results = [bidi.run(t, fetches) for t in (one, two)]
    checks["mv2_blocking_webrequest_stops_requests"] = (
        control == "11" and seen == 1 and bool(blocked)
        and results == ["10", "10"] and server.hits["/blocked"] == settled)

    bidi.call("webExtension.install", extensionData=extension(
        root, "mv3", MARKER, background=MARKER_BG, content=MARKER_JS))
    marked = [bidi.open(base + "/page") for _ in range(2)]
    ids = [until(lambda: bidi.run(t, "() => document.documentElement.dataset.nativeTab"))
           for t in marked]
    checks["mv3_messaging_sees_distinct_native_tabs"] = all(ids) and ids[0] != ids[1]
    return checks, notes


def stop(process):
    """Only signal the process group this script created."""
    for kind in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(process.pid, kind)
        except (ProcessLookupError, PermissionError):
            pass
        try:
            process.wait(5)
        except subprocess.TimeoutExpired:
            continue
        break


@contextlib.contextmanager
def scratch():
    path = tempfile.mkdtemp(prefix="probe-firefox-")
    try:
        yield path
    finally:
        if sys.platform == "darwin":
            # macOS denies deletion of the standard folders it adds to a home.
            subprocess.run(["/bin/chmod", "-RN", path], check=False)
        shutil.rmtree(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    default = "/Applications/Firefox.app/Contents/MacOS/firefox"
    if not os.path.exists(default):
        default = shutil.which("firefox")
    parser.add_argument("--firefox", default=default)
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if not args.firefox:
        parser.error("Firefox not found, pass --firefox PATH")

    with scratch() as tmp:
        root = Path(tmp).resolve()
        home, profile = root / "home", root / "profile"
        home.mkdir()
        profile.mkdir()
        (profile / "user.js").write_text("".join(
            f"user_pref({json.dumps(k)}, {json.dumps(v)});\n" for k, v in PREFS.items()))
        env = {k: v for k, v in os.environ.items() if k in ("PATH", "TMPDIR", "LANG", "USER")}
        env.update(HOME=str(home), CFFIXED_USER_HOME=str(home), MOZ_HEADLESS="1",
                   MOZ_CRASHREPORTER_DISABLE="1")
        server = Server()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        log = root / "stderr.log"
        start = time.monotonic()
        with log.open("wb") as err:
            process = subprocess.Popen(
                [args.firefox, "--headless", "--no-remote", "--profile", str(profile),
                 "--remote-debugging-port", "0", "--remote-allow-system-access", "about:blank"],
                env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=err,
                start_new_session=True)
        # A wedged browser fails the pending read instead of hanging the probe.
        watchdog = threading.Timer(60, stop, [process])
        watchdog.daemon = True
        watchdog.start()
        try:
            found = until(lambda: process.poll() is not None or re.search(
                r"WebDriver BiDi listening on ws://127\.0\.0\.1:(\d+)", log.read_text("utf8", "replace")), 30)
            if not found or found is True:
                raise RuntimeError("Firefox did not start:\n" + log.read_text("utf8", "replace")[-2000:])
            ready = time.monotonic() - start
            bidi = BiDi(int(found.group(1)), 30)
            checks, notes = probe(bidi, server, root, profile)
            notes["startup_seconds"] = round(ready, 2)
            bidi.call("browser.close")
            try:
                checks["clean_exit"] = process.wait(15) == 0
            except subprocess.TimeoutExpired:
                checks["clean_exit"] = False
        finally:
            watchdog.cancel()
            stop(process)
            server.shutdown()

    if args.json:
        print(json.dumps({"checks": checks, "notes": notes}, indent=2))
    else:
        for name, passed in checks.items():
            print("PASS" if passed else "FAIL", name)
        for name, value in notes.items():
            print(f"{name}: {value}")
    return 0 if all(checks.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
