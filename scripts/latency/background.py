"""Time Chromium input through Core Animation submission without using the desktop."""
import contextlib
import json
import os
import random
import select
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HOST = ROOT / "target/debug/examples/latency_host"
HELIUM = Path("/Applications/Helium.app/Contents/MacOS/Helium")
WARMUPS = 4
INPUTS = {"MOUSE_PRESSED": ("Click", "pointerdown"), "KEY_PRESSED": ("Key", "keydown")}


class Pipe:
    """One isolated child. Chromium reads NUL-delimited DevTools JSON on fd 3 and writes on 4."""

    def __init__(self, writer, reader):
        self.writer, self.reader = writer, reader
        self.pending = bytearray()
        self.serial = 0
        self.stream = None

    def receive(self):
        while 0 not in self.pending:
            if not select.select([self.reader], [], [], 15)[0]:
                raise TimeoutError("DevTools pipe timed out")
            chunk = os.read(self.reader.fileno(), 256 * 1024)
            if not chunk:
                raise EOFError("DevTools pipe closed")
            self.pending.extend(chunk)
        packet, _, self.pending = self.pending.partition(b"\0")
        reply = json.loads(packet)
        if reply.get("method") == "Tracing.tracingComplete":
            if reply["params"].get("dataLossOccurred"):
                raise ValueError("Incomplete Chromium trace")
            self.stream = reply["params"]["stream"]
        return reply

    def call(self, method, session=None, **params):
        self.serial += 1
        request = dict(id=self.serial, method=method, params=params)
        if session:
            request["sessionId"] = session
        self.writer.write(json.dumps(request).encode() + b"\0")
        self.writer.flush()
        while True:
            reply = self.receive()
            if reply.get("id") == self.serial:
                if "error" in reply:
                    raise RuntimeError(f"{method} failed: {reply['error']}")
                return reply["result"]

    def prepare(self, workload=None):
        deadline = time.monotonic() + 15
        while True:
            targets = self.call("Target.getTargets")["targetInfos"]
            pages = [t for t in targets if t["type"] == "page"]
            if len(pages) == 1:
                break
            if time.monotonic() >= deadline:
                raise TimeoutError("Expected one private test page")
            time.sleep(.05)
        self.page = self.call("Target.attachToTarget", targetId=pages[0]["targetId"],
                              flatten=True)["sessionId"]
        self.call("Emulation.setFocusEmulationEnabled", self.page, enabled=True)
        self.workload = workload
        url = (HERE / "page.html").as_uri()
        if workload:
            url = (HERE / "complex.html").as_uri() + "#" + workload
        self.call("Page.navigate", self.page, url=url)

    def check_workload(self, expected):
        if not self.workload:
            return
        reply = self.call("Runtime.evaluate", self.page, returnByValue=True, expression="""
            [workload, ready, revision, document.querySelectorAll('article').length,
             [...document.images].every(img => img.complete && img.naturalWidth > 0)]
        """)
        state = reply["result"].get("value")
        articles = {"dashboard": 9, "feed": 240}[self.workload]
        if state != [self.workload, True, expected, articles, True]:
            raise ValueError(f"Unexpected workload state {state}, expected revision {expected}")

    def vary_shape(self):
        """Exercise a new opaque fill and corner radius on every input."""
        reply = self.call("Runtime.evaluate", self.page, expression="""
            (() => {
                let step = 0;
                const vary = () => {
                    ++step;
                    marker.style.backgroundColor = `hsl(${(step * 137) % 360} 70% 50%)`;
                    marker.style.borderRadius = `${step % 36 + 1}px`;
                };
                addEventListener('pointerdown', vary);
                addEventListener('keydown', vary);
            })()
        """)
        if "exceptionDetails" in reply:
            raise ValueError("Could not configure the varying shape")

    def start(self):
        result = self.call("Runtime.evaluate", self.page, returnByValue=True, expression="""
            [innerWidth, innerHeight, devicePixelRatio, document.hasFocus(),
             document.visibilityState, document.title, typeof n === 'number' && n > 8]
        """)
        info = result["result"].get("value")
        if info != [1160, 685, 2, True, "visible", "Input latency test", True]:
            raise ValueError(f"Unexpected page or viewport {info}")
        gpu = self.call("SystemInfo.getInfo")["gpu"]["featureStatus"]
        if gpu["gpu_compositing"] != "enabled":
            raise ValueError("GPU compositing required")
        self.call("Tracing.start", categories="input,latency,devtools.timeline,viz,gpu",
                  transferMode="ReturnAsStream")

    def press(self, kind):
        if kind == "Click":
            event = "Input.dispatchMouseEvent"
            params = dict(x=580, y=342, button="left", clickCount=1)
            self.call(event, self.page, type="mousePressed", buttons=1, **params)
            time.sleep(.028)
            self.call(event, self.page, type="mouseReleased", buttons=0, **params)
        else:
            event = "Input.dispatchKeyEvent"
            params = dict(key="a", code="KeyA", windowsVirtualKeyCode=65, nativeVirtualKeyCode=0)
            self.call(event, self.page, type="keyDown", text="a", **params)
            time.sleep(.028)
            self.call(event, self.page, type="keyUp", **params)

    def trace(self, path):
        self.call("Tracing.end")
        while not self.stream:
            self.receive()
        with path.open("w") as output:
            while True:
                chunk = self.call("IO.read", handle=self.stream, size=512 * 1024)
                if chunk.get("base64Encoded"):
                    raise ValueError("Expected a JSON trace")
                output.write(chunk["data"])
                if chunk["eof"]:
                    break
        self.call("IO.close", handle=self.stream)
        self.stream = None


# Map descriptors only in the new interpreter, before exec. Never replace the
# caller's descriptors, bind a debugging port, or contact an existing process.
EXEC = """
import os, sys
os.dup2(int(sys.argv[1]), 3)
os.dup2(int(sys.argv[2]), 4)
os.set_inheritable(3, True)
os.set_inheritable(4, True)
os.execv(sys.argv[3], sys.argv[3:])
"""


@contextlib.contextmanager
def profile_directory():
    # A Chromium utility process can finish its final write just after browser exit.
    directory = tempfile.mkdtemp()
    try:
        yield directory
    finally:
        for attempt in range(5):
            try:
                shutil.rmtree(directory)
                break
            except FileNotFoundError:
                if not os.path.exists(directory):
                    break
            except OSError:
                if attempt == 4:
                    raise
            time.sleep(.1)


@contextlib.contextmanager
def launch(app, log, *, workload=None):
    browser = app == "Browser"
    flags = ["--headless", "--remote-debugging-pipe", "--use-mock-keychain",
             "--disable-background-networking", "--no-first-run", "--disable-extensions",
             "--window-size=1168,755", "--force-device-scale-factor=2"]
    env = {k: v for k, v in os.environ.items() if not k.startswith(("BROWSER_", "RUNE_"))}
    with contextlib.ExitStack() as stack:
        profile = stack.enter_context(profile_directory())
        if browser:
            env["BROWSER_CHROMIUM_PROFILE"] = profile
            args = [HOST, *flags]
        else:
            args = [HELIUM, *flags, "--user-data-dir=" + profile, "about:blank"]
        child_in, writer = os.pipe()
        reader, child_out = os.pipe()
        pipe = Pipe(stack.enter_context(os.fdopen(writer, "wb")),
                    stack.enter_context(os.fdopen(reader, "rb")))
        with os.fdopen(child_in) as rx, os.fdopen(child_out, "wb") as tx:
            process = subprocess.Popen(
                [sys.executable, "-c", EXEC, str(child_in), str(child_out), *args],
                env=env, pass_fds=(rx.fileno(), tx.fileno()), stdin=subprocess.PIPE,
                stdout=subprocess.DEVNULL, stderr=stack.enter_context(log.open("w")))
        try:
            if browser:
                for cmd in ({"CreateLayer": "about:blank"}, {"Resize": [1160, 685, 2., [0, 0]]},
                            {"Visible": True}, {"Focus": True}):
                    process.stdin.write(json.dumps([1, cmd]).encode() + b"\n")
                process.stdin.flush()
            pipe.prepare(workload)
            yield pipe
        finally:
            if not browser and process.poll() is None:
                with contextlib.suppress(OSError, EOFError):
                    pipe.call("Browser.close")
            process.stdin.close()
            if browser:
                # Let CEF shut down using its regular stdin EOF before closing DevTools.
                with contextlib.suppress(subprocess.TimeoutExpired):
                    process.wait(timeout=2)
            pipe.writer.close()
            if process.wait(timeout=15):
                raise RuntimeError(f"{app} exited abnormally, see {log}")


def analyze(events, count, *, workload=None):
    """Require a DOM press, paint, draw and GPU commit in each input interval."""
    events = sorted((e for e in events if "ts" in e), key=lambda e: e["ts"])
    starts = [(i, e["args"]["event_latency"]) for i, e in enumerate(events)
              if e["name"] == "EventLatency" and e["ph"] == "b"
              and e["args"]["event_latency"]["event_type"] in INPUTS]
    if [s["event_type"] for _, s in starts] != list(INPUTS) * (count + WARMUPS):
        raise ValueError("Missing, duplicate or out-of-order input")
    samples = []
    for i, (index, meta) in enumerate(starts):
        number = i // 2 - WARMUPS
        if number < 0:
            continue
        if abs(meta.get("vsync_interval_ms", 0) - 1000 / 60) > .2:
            raise ValueError(f"Unexpected compositor interval {meta.get('vsync_interval_ms')}")
        kind, dom = INPUTS[meta["event_type"]]
        end = starts[i + 1][0] if i + 1 < len(starts) else len(events)
        span = events[index:end]
        dispatch = [e for e in span if e["name"] == "EventDispatch"
                    and e["args"]["data"]["type"] == dom]
        commits = [e for e in span if e["name"] == "CommitPresentedFrameToCA" and e["ph"] == "X"]
        if len(dispatch) != 1 or len(commits) != 1:
            raise ValueError(f"{kind} {number} has an ambiguous response")
        begin, finish = dispatch[0]["ts"], commits[0]["ts"]
        paints = [e["ts"] for e in span if e["name"] == "Paint" and e["ts"] >= begin]
        if not paints or not any(e["name"] == "Display::DrawAndSwap" and paints[0] <= e["ts"] <= finish
                                 for e in span):
            raise ValueError(f"{kind} {number} missing a matching paint and draw")
        if workload:
            nodes = {e["args"]["data"].get("nodeName") for e in span
                     if e["name"] == "Paint" and begin <= e["ts"] <= finish}
            if "HTML" not in nodes or (workload == "feed" and "ASIDE" not in nodes):
                raise ValueError(f"{kind} {number} missing page content paint")
            layout = any(e["name"] == "Layout" and begin <= e["ts"] <= paints[0] for e in span)
            raster = any(e["name"] == "RasterDecoderImpl::DoEndRasterCHROMIUM"
                         and e["ph"] == "X" and paints[0] <= e["ts"]
                         and e["ts"] + e["dur"] <= finish for e in span)
            if not layout or not raster:
                raise ValueError(f"{kind} {number} missing layout or GPU raster")
        start = events[index]["ts"]
        stop = finish + commits[0]["dur"]
        samples.append((kind, number, start / 1000, stop / 1000, (stop - start) / 1000))
    return samples


def pair(apps, number, count, output, *, vary_shape=False, workload=None):
    with contextlib.ExitStack() as stack:
        pipes = {}
        for app in apps:
            log = output / f"{number}-{app}.log"
            pipes[app] = stack.enter_context(launch(app, log, workload=workload))
        time.sleep(4)
        for pipe in pipes.values():
            pipe.check_workload(0)
            if vary_shape:
                pipe.vary_shape()
            pipe.start()
        rng = random.Random(number)
        for i in range(count + WARMUPS):
            for kind in ("Click", "Key"):
                for app in (apps if i % 2 == 0 else apps[::-1]):
                    time.sleep(rng.uniform(.075, .125))
                    pipes[app].press(kind)
        time.sleep(.25)
        for app in apps:
            pipes[app].trace(output / f"{number}-{app}.json")
            pipes[app].check_workload(2 * (count + WARMUPS))
    for app in apps:
        with (output / f"{number}-{app}.json").open() as f:
            yield app, analyze(json.load(f)["traceEvents"], count, workload=workload)


def build():
    subprocess.run(["cargo", "build", "--locked", "-p", "browser", "--example", "latency_host",
                    "--target-dir", ROOT / "target"], cwd=ROOT, check=True)
