"""Compare keyboard and click latency on macOS, headless by default."""
import argparse
import bisect
import csv
import math
import os
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from collections import defaultdict
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

if __package__:
    from . import background as headless
else:
    import background as headless

HERE = Path(__file__).resolve().parent
TARGET = HERE.parents[1] / "target"
BROWSER = TARGET / "debug/browser"
HELIUM = headless.HELIUM


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith("/viewport/"):
            self.server.viewport = self.path.split("/")[-1]
            self.send_response(204)
            self.end_headers()
            self.server.ready.set()
        elif self.path == "/":
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write((HERE / "page.html").read_bytes())
        else:
            self.send_error(404)

    def log_message(self, *args):
        pass


def trial(app, helper, path, count):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("BROWSER_", "RUNE_"))}
    with tempfile.TemporaryDirectory() as profile, HTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.ready = threading.Event()
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/"
        if app == "Browser":
            args = [BROWSER, "--temporary", "--no-ublock", url]
        else:
            args = [HELIUM, "--user-data-dir=" + profile, "--use-mock-keychain",
                    "--password-store=basic", "--disable-background-networking", "--disable-sync",
                    "--no-first-run", "--no-default-browser-check", "--disable-extensions",
                    "--window-position=176,95", "--window-size=1160,717", "--app=" + url]
        with path.with_suffix(".log").open("w") as log, path.open("w") as raw:
            process = subprocess.Popen(args, env=env, stdout=log, stderr=log)
            try:
                if not server.ready.wait(10):
                    raise RuntimeError(f"{app} did not load the test page")
                print("V", server.viewport, sep=",", file=raw, flush=True)
                time.sleep(0.5)
                subprocess.run([helper, str(process.pid), str(count)], stdout=raw,
                               check=True, timeout=count + 15)
            finally:
                if process.poll() is None:
                    if app == "Browser":
                        subprocess.run([helper, str(process.pid), "quit"], timeout=5)
                    else:
                        process.terminate()
                process.wait(timeout=10)
                server.shutdown()


def analyze(path, count):
    with path.open() as source:
        rows = list(csv.reader(source))
    viewport, display = rows[0][1], rows[1][1]
    frames = sorted((float(t), int(c), mask, int(pulse))
                    for _, t, c, mask, pulse, _ in (r for r in rows if r[0] == "F"))
    events = [(r[1], int(r[2]), float(r[3])) for r in rows if r[0] == "I"]
    if [(kind, i) for kind, i, _ in events] != [(k, i) for k in "CK" for i in range(-4, count)]:
        raise ValueError(f"{path.name} has an incomplete input sequence")
    times = [f[0] for f in frames]
    calibration = times[:bisect.bisect_left(times, events[0][2])]
    if len(calibration) < 3:
        raise ValueError(f"{path.name} missing calibration")
    interval = statistics.median(b - a for a, b in zip(calibration, calibration[1:]))
    samples = []
    for index, (kind, i, start) in enumerate(events):
        if i < 0:
            continue
        stop = events[index + 1][2] if index + 1 < len(events) else start + 395
        left = bisect.bisect_right(times, start)
        window = frames[left - 1:bisect.bisect_left(times, stop)]
        if not window or any(abs(c) < 120 or mask != window[0][2] or 60 <= pulse <= 225
                             for _, c, mask, pulse in window):
            raise ValueError(f"{path.name} {kind}{i} marker moved")
        transitions = [b[0] for a, b in zip(window, window[1:]) if a[1] * b[1] < 0]
        if len(transitions) != 1:
            raise ValueError(f"{path.name} {kind}{i} had {len(transitions)} color changes")
        samples.append(("Click" if kind == "C" else "Key", i, start, transitions[0],
                        round(transitions[0] - start, 4)))
    return viewport, display, interval, samples


def displayed(count, pairs, output):
    baseline = None
    with tempfile.TemporaryDirectory() as tmp:
        helper = Path(tmp) / "measure"
        frameworks = "AppKit ScreenCaptureKit ApplicationServices CoreVideo CoreMedia CoreGraphics"
        subprocess.run(["xcrun", "clang", "-fobjc-arc", "-O2", HERE / "measure.m",
                        *(arg for f in frameworks.split() for arg in ("-framework", f)),
                        "-o", helper], check=True)
        for pair in range(pairs):
            for app in (("Helium", "Browser") if pair % 2 else ("Browser", "Helium")):
                path = output / f"{pair + 1}-{app}.csv"
                print(f"Pair {pair + 1} of {pairs} · {app}", flush=True)
                trial(app, helper, path, count)
                viewport, display, interval, samples = analyze(path, count)
                print(f"{viewport} · display {display} · {interval:.2f} ms refresh", flush=True)
                if baseline is None:
                    baseline = viewport, display, interval
                if (viewport, display) != baseline[:2] or abs(interval - baseline[2]) > 0.5:
                    raise ValueError("Different viewports, displays or refresh intervals")
                yield pair + 1, app, samples


def background(count, pairs, output, *, vary_shape=False, workload=None):
    for number in range(1, pairs + 1):
        apps = ("Browser", "Helium") if number % 2 else ("Helium", "Browser")
        print(f"Pair {number} of {pairs} · headless, interleaved inputs", flush=True)
        for app, samples in headless.pair(apps, number, count, output, vary_shape=vary_shape,
                                          workload=workload):
            yield number, app, samples


def report(groups):
    """Keep the pooled median and the repeatability across launches distinct."""
    for (app, kind), runs in sorted(groups.items()):
        values = sorted(value for run in runs.values() for value in run)
        p95 = values[math.ceil(len(values) * 0.95) - 1]
        print(f"{app} {kind} n={len(values)} median={statistics.median(values):.3f} ms "
              f"p95={p95:.3f} ms mean={statistics.mean(values):.3f} ms")
    for kind in sorted({kind for _, kind in groups}):
        browser = groups.get(("Browser", kind), {})
        helium = groups.get(("Helium", kind), {})
        if browser.keys() != helium.keys() or any(
                len(browser[i]) != len(helium[i]) for i in browser):
            raise ValueError(f"{kind} missing a paired trial or sample")
        gaps = [statistics.median(browser[i]) - statistics.median(helium[i])
                for i in sorted(browser)]
        wins = sum(gap < 0 for gap in gaps)
        print(f"{kind} · Browser faster in {wins}/{len(gaps)} pairs "
              f"({gaps.count(0)} tied) · median gaps in ms (Browser − Helium) "
              + ", ".join(f"{gap:+.3f}" for gap in gaps))


def measure(count, pairs, foreground=False, *, vary_shape=False, workload=None):
    if workload and (foreground or vary_shape or workload not in ("dashboard", "feed")):
        raise ValueError("Choose one headless workload")
    if foreground and vary_shape:
        raise ValueError("Varying the shape requires the headless test")
    if sys.platform != "darwin":
        raise RuntimeError("Latency comparison requires macOS")
    if not HELIUM.is_file():
        raise FileNotFoundError(HELIUM)
    if foreground:
        if not BROWSER.is_file():
            raise FileNotFoundError(BROWSER)
        print("Foreground · OS event post to WindowServer display timestamp")
    else:
        headless.build()
        print("Headless · Chromium EventLatency to Core Animation commit, 60 Hz")
    if vary_shape:
        print("Varying fill and corner radius on every press")
    prefix = "latency-vary-" if vary_shape else "latency-"
    if workload:
        print(f"Complex workload · {workload}")
        prefix = f"latency-{workload}-"
    output = Path(tempfile.mkdtemp(prefix=prefix, dir=TARGET))
    print(f"Writing raw data to {output}", flush=True)
    groups = defaultdict(lambda: defaultdict(list))
    runs = (displayed(count, pairs, output) if foreground else
            background(count, pairs, output, vary_shape=vary_shape, workload=workload))
    with (output / "samples.csv").open("w") as csv_file:
        writer = csv.writer(csv_file)
        endpoint = "display_ms" if foreground else "commit_ms"
        writer.writerow(["app", "pair", "input", "index", "input_ms", endpoint, "latency_ms"])
        for number, app, samples in runs:
            for sample in samples:
                writer.writerow([app, number, *sample])
                groups[app, sample[0]][number].append(sample[-1])
            csv_file.flush()
    report(groups)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--count", type=int, default=48, help="timed presses per kind per app per pair")
    parser.add_argument("--pairs", type=int, default=2, help="pairs of runs, alternating launch order")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--workload", choices=("dashboard", "feed"),
                      help="redraw SVG charts or reflow an image feed on every press")
    mode.add_argument("--vary-shape", action="store_true",
                      help="change fill and radius on every press in both headless browsers")
    mode.add_argument("--foreground", action="store_true",
                      help="open visible windows and measure macOS display frames with screen capture")
    args = parser.parse_args()
    if not 1 <= args.count <= 1000 or args.pairs < 1:
        parser.error("use at least one pair and 1 to 1000 samples")
    measure(args.count, args.pairs, args.foreground, vary_shape=args.vary_shape,
            workload=args.workload)
