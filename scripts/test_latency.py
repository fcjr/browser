"""Offline latency checks and an opt-in headless Chromium integration test."""
import json
import os
import platform
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

from latency import run
from latency.run import analyze


class LatencyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.raw = Path(tmp.name) / "raw.csv"
        self.lines = ["V,1160x685@2", "B,1,1160,780"]
        for t in (0, 8, 16, 24):
            self.lines.append(f"F,{t},148,ffffffff,34,{t + 3}")
        t, color = 0, 148
        for kind in "CK":
            for i in range(-4, 1):
                t += 200
                self.lines.append(f"I,{kind},{i},{t},{t + 1}")
                self.lines.append(f"F,{t + 4},{color},ffffffff,34,{t + 5}")
                color = -color
                self.lines.append(f"F,{t + 13},{color},ffffffff,34,{t + 20}")

    def read(self):
        self.raw.write_text("\n".join(self.lines))
        return analyze(self.raw, 1)

    def test_uses_first_changed_display_time_after_warmups(self):
        viewport, display, interval, samples = self.read()
        self.assertEqual((viewport, display, interval), ("1160x685@2", "1", 8))
        self.assertEqual(samples, [("Click", 0, 1000, 1013, 13), ("Key", 0, 2000, 2013, 13)])

    def test_rejects_missing_response(self):
        self.lines.pop()
        with self.assertRaisesRegex(ValueError, "0 color changes"):
            self.read()

    def test_rejects_motion(self):
        self.lines[-1] = self.lines[-1].replace("ffffffff", "0fffffff")
        with self.assertRaisesRegex(ValueError, "marker moved"):
            self.read()

    def test_rejects_truncated_run(self):
        del self.lines[-3:]
        with self.assertRaisesRegex(ValueError, "incomplete input"):
            self.read()


class BackgroundLatencyTests(unittest.TestCase):
    def setUp(self):
        from latency.background import WARMUPS
        self.trace = []
        for i in range(WARMUPS + 1):
            for name, event in [("MOUSE_PRESSED", "pointerdown"), ("KEY_PRESSED", "keydown")]:
                t = len(self.trace) * 1000
                self.trace.extend([
                    dict(name="EventLatency", ph="b", ts=t,
                         args={"event_latency": {"event_type": name, "vsync_interval_ms": 16.666}}),
                    dict(name="EventDispatch", ts=t+20, args={"data": {"type": event}}),
                    dict(name="Paint", ts=t+50),
                    dict(name="Display::DrawAndSwap", ts=t+70),
                    dict(name="CommitPresentedFrameToCA", ph="X", ts=t+100, dur=10),
                ])

    def analyze(self):
        from latency.background import analyze
        return analyze(reversed(self.trace), 1)

    def test_uses_completed_gpu_commit_and_ignores_warmups(self):
        self.assertEqual(self.analyze(), [("Click", 0, 40., 40.11, .11),
                                          ("Key", 0, 45., 45.11, .11)])

    def test_complex_press_requires_layout_and_gpu_raster(self):
        from latency import background
        for event in self.trace.copy():
            if event["name"] == "Paint":
                event["args"] = {"data": {"nodeName": "HTML"}}
                self.trace.append(dict(name="Layout", ts=event["ts"] - 5))
                self.trace.append(dict(name="RasterDecoderImpl::DoEndRasterCHROMIUM",
                                       ph="X", ts=event["ts"] + 10, dur=5))
        self.assertEqual(len(background.analyze(self.trace, 1, workload="dashboard")), 2)
        with self.assertRaisesRegex(ValueError, "page content"):
            background.analyze(self.trace, 1, workload="feed")
        self.trace[-1]["dur"] += 100
        with self.assertRaisesRegex(ValueError, "GPU raster"):
            background.analyze(self.trace, 1, workload="dashboard")
        self.trace[-1]["dur"] -= 100
        self.trace.pop(-2)
        with self.assertRaisesRegex(ValueError, "layout"):
            background.analyze(self.trace, 1, workload="dashboard")

    def test_rejects_ambiguous_frame(self):
        self.trace.append(self.trace[-1])
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            self.analyze()

    def test_requires_dom_event_and_paint(self):
        self.trace.pop(-3)
        with self.assertRaisesRegex(ValueError, "paint"):
            self.analyze()

    def test_rejects_different_compositor_cadence(self):
        self.trace[-5]["args"]["event_latency"]["vsync_interval_ms"] = 8.33
        with self.assertRaisesRegex(ValueError, "interval"):
            self.analyze()

    def test_missing_input_invalidates_the_pair(self):
        self.trace.pop(-5)
        with self.assertRaisesRegex(ValueError, "out-of-order"):
            self.analyze()


@unittest.skipUnless(sys.platform == "darwin" and os.getenv("BROWSER_TEST_RASTER") == "1",
                     "requires a patched macOS Chromium build")
class LiveRasterTests(unittest.TestCase):
    def test_svg_path_round_trip(self):
        from latency import background as engine
        engine.build()
        with tempfile.TemporaryDirectory() as tmp, engine.launch(
                "Browser", Path(tmp) / "host.log", workload="dashboard") as pipe:
            time.sleep(4)
            pipe.check_workload(0)
            # Geometry as read by the pinned upstream engine. In particular,
            # 123456789 must keep Blink's right-to-left floating point rounding.
            cases = {
                "M1 2 4 6l-3 -4": [10, 1, 2],
                "m1 2 3 4L1 2": [10, 1, 2],
                "M0 0Q2 0 4 0T8 0t4 0": [12, 12, 0],
                "M-1.5e1+.5 L-12 4.5": [5, -12, 4.5],
                "M0 0L9999999 0": [9999999, 9999999, 0],
                "M0 0L123456789 0": [123456784, 123456784, 0],
                "M0 0L0000000010 0": [10, 10, 0],
                "M0 0L8 0L3e+ 4": [8, 8, 0],
                "M1 2l3 4" * 500: [2500, 4, 6],
            }
            expression = json.dumps(list(cases)) + """.map(d => {
                const path = document.querySelector("path");
                path.setAttribute("d", d);
                const length = path.getTotalLength();
                const {x, y} = path.getPointAtLength(length);
                return [length, x, y];
            })"""
            reply = pipe.call("Runtime.evaluate", pipe.page, returnByValue=True,
                              expression=expression)
            self.assertNotIn("exceptionDetails", reply)
            self.assertEqual(reply["result"]["value"], list(cases.values()))

    def test_complex_repaints_use_worker_tiles(self):
        from latency import background as engine
        engine.build()
        # At the fixed 2320 x 1370 device viewport the charts fit in one
        # tile. The feed also has separately composited sticky content.
        for workload, tiles in (("dashboard", 1), ("feed", 3)):
            with self.subTest(workload=workload), tempfile.TemporaryDirectory() as tmp:
                output = Path(tmp)
                (_, rows), = engine.pair(("Browser",), 1, 3, output, workload=workload)
                events = json.loads((output / "1-Browser.json").read_text())["traceEvents"]
                for kind, index, start, stop, _ in rows:
                    names = [e["name"] for e in events if start <= e.get("ts", 0) / 1000 <= stop]
                    context = f"{workload} {kind} {index}"
                    self.assertEqual(names.count("RasterImplementation::RasterCHROMIUM"),
                                     tiles, context)
                    if workload == "dashboard":
                        self.assertEqual(names.count("RasterImplementation::StreamRaster"),
                                         1, context)
                    self.assertNotIn("GpuRasterBufferProvider::ReuseShapeRaster", names, context)
                    self.assertNotIn("TileManager::InlineGpuTile", names, context)

    def test_simple_repaints_and_worker_fallback(self):
        from latency import background as engine
        engine.build()
        with tempfile.TemporaryDirectory() as tmp, engine.launch(
                "Browser", Path(tmp) / "host.log") as pipe:
            time.sleep(4)  # Let the calibration animation finish.
            native = int(platform.mac_ver()[0].split(".")[0]) >= 14
            for content, change, route in [
                ("plain", "", "reuse"),
                ("text", 'marker.textContent = "Test text"', "worker"),
                ("gradient", 'marker.textContent = ""; marker.style.backgroundImage = '
                             '"linear-gradient(transparent, #ff09)"', "worker"),
                ("restored", 'marker.style.backgroundImage = ""', "reuse"),
                ("colors", """
                    let hue = 0;
                    const recolor = () => marker.style.backgroundColor =
                        `hsl(${hue += 17} 80% 60%)`;
                    addEventListener("pointerdown", recolor);
                    addEventListener("keydown", recolor);
                """, "inline"),
                ("radii", """
                    removeEventListener("pointerdown", recolor);
                    removeEventListener("keydown", recolor);
                    marker.style.backgroundColor = "";
                    let radius = 0;
                    const reshape = () => marker.style.borderRadius = `${++radius * 3}px`;
                    addEventListener("pointerdown", reshape);
                    addEventListener("keydown", reshape);
                """, "quad"),
                ("asymmetric", """
                    removeEventListener("pointerdown", reshape);
                    removeEventListener("keydown", reshape);
                    radius = 0;
                    const asymmetric = () => marker.style.borderRadius =
                        `${++radius * 3}px 12px 0 0`;
                    addEventListener("pointerdown", asymmetric);
                    addEventListener("keydown", asymmetric);
                """, "inline"),
                ("rotated", """
                    removeEventListener("pointerdown", asymmetric);
                    removeEventListener("keydown", asymmetric);
                    marker.style.borderRadius = "12px";
                    marker.style.transform = "rotate(8deg)";
                """, "tiled"),
                ("unrotated", 'marker.style.transform = ""', "quad"),
                ("rounded-text", 'marker.textContent = "Text"', "worker"),
            ]:
                with self.subTest(content=content):
                    if route == "quad" and not native:
                        route = "inline" if content == "radii" else "tiled"
                    if change:
                        reply = pipe.call("Runtime.evaluate", pipe.page, expression=change)
                        self.assertNotIn("exceptionDetails", reply)
                        time.sleep(.35)
                    pipe.start()
                    for _ in range(engine.WARMUPS + 3):
                        for kind in ("Click", "Key"):
                            time.sleep(.08)
                            pipe.press(kind)
                    time.sleep(.2)
                    path = Path(tmp) / f"{content}.json"
                    pipe.trace(path)
                    events = json.loads(path.read_text())["traceEvents"]
                    rows = engine.analyze(events, 3)
                    hits = 0
                    for kind, index, start, stop, _ in rows:
                        names = {e["name"] for e in events
                                 if start <= e.get("ts", 0) / 1000 <= stop}
                        context = f"{content} {kind} {index}"
                        quad = "PictureLayerImpl::RoundedFillQuad" in names
                        reused = "GpuRasterBufferProvider::ReuseShapeRaster" in names
                        hits += reused
                        self.assertEqual(quad, route == "quad", context)
                        self.assertEqual("CARendererLayerTree::NativeRoundedFill" in names,
                                         quad, context)
                        self.assertEqual("GpuRasterBufferProvider::EarlyRasterFlush" in names,
                                         not quad, context)
                        self.assertNotIn("GpuChannelHost::VerifyFlush", names)
                        self.assertNotIn("RasterImplementation::StreamRaster", names, context)
                        if route != "tiled":
                            self.assertEqual("TileManager::InlineGpuTile" in names,
                                             route in ("inline", "reuse"), context)
                        self.assertEqual("RasterImplementation::RasterCHROMIUM" in names,
                                         not (quad or reused), context)
                    # Pool availability varies. A changed shape must always miss.
                    if route != "tiled":
                        self.assertEqual(hits > 0, route == "reuse", content)


class ReportTests(unittest.TestCase):
    def test_pair_wins_are_order_independent_and_exclude_ties(self):
        with patch("builtins.print") as output:
            run.report({
                ("Helium", "Key"): {2: [2, 2], 1: [3, 3], 3: [3, 3]},
                ("Browser", "Key"): {1: [2, 2], 2: [3, 3], 3: [2, 4]},
            })
        self.assertIn("median=2.500 ms", output.call_args_list[0].args[0])
        self.assertIn("1/3 pairs (1 tied)", output.call_args.args[0])
        self.assertTrue(output.call_args.args[0].endswith("-1.000, +1.000, +0.000"))

    def test_incomplete_pairs_cannot_count_as_wins(self):
        with patch("builtins.print"), self.assertRaisesRegex(ValueError, "missing"):
            run.report({("Browser", "Click"): {1: [1]}, ("Helium", "Click"): {2: [2]}})

    def test_missing_samples_cannot_count_as_wins(self):
        with patch("builtins.print"), self.assertRaisesRegex(ValueError, "sample"):
            run.report({("Browser", "Click"): {1: [1]}, ("Helium", "Click"): {1: [2, 3]}})


class ModeTests(unittest.TestCase):
    def test_complex_workloads_are_isolated_and_headless(self):
        for workload in ("dashboard", "feed"):
            with self.assertRaisesRegex(ValueError, "headless"):
                run.measure(8, 2, foreground=True, workload=workload)
            with self.assertRaisesRegex(ValueError, "headless"):
                run.measure(8, 2, vary_shape=True, workload=workload)
            with patch.object(run.headless, "pair", return_value=[]) as pair, patch("builtins.print"):
                list(run.background(8, 2, Path("out"), workload=workload))
                self.assertEqual([c.kwargs["workload"] for c in pair.call_args_list],
                                 [workload, workload])

    def test_partial_update_or_unloaded_image_invalidates_trial(self):
        from latency import background
        pipe = background.Pipe(None, None)
        pipe.page, pipe.workload = "page", "feed"
        for revision, loaded in [(9, True), (10, False), (10, True)]:
            state = ["feed", True, revision, 240, loaded]
            with patch.object(pipe, "call", return_value={"result": {"value": state}}):
                if revision == 10 and loaded:
                    pipe.check_workload(10)
                else:
                    with self.assertRaisesRegex(ValueError, "workload state"):
                        pipe.check_workload(10)

    def test_varying_shape_is_headless_only(self):
        with self.assertRaisesRegex(ValueError, "headless"):
            run.measure(8, 2, foreground=True, vary_shape=True)
        with patch.object(run.headless, "pair", return_value=[]) as pair, patch("builtins.print"):
            list(run.background(8, 2, Path("out"), vary_shape=True))
            self.assertEqual(pair.call_count, 2)
            self.assertTrue(all(call.kwargs["vary_shape"] for call in pair.call_args_list))

    def test_default_never_starts_a_desktop_trial(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(run, "TARGET", Path(tmp)), \
                patch.object(run.sys, "platform", "darwin"), patch.object(run, "HELIUM", Path(__file__)), \
                patch.object(run.headless, "build"), patch.object(run.headless, "pair", return_value=[]) as pair, \
                patch.object(run, "displayed") as displayed, patch("builtins.print"):
            run.measure(8, 2)
            displayed.assert_not_called()
            self.assertEqual([call.args[0] for call in pair.call_args_list],
                             [("Browser", "Helium"), ("Helium", "Browser")])
            samples, = Path(tmp).glob("latency-*/samples.csv")
            self.assertIn("commit_ms", samples.read_text())
