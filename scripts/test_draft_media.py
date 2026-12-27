"""Opt-in macOS test. Requires cargo build --example latency_host -p browser.

A private DevTools pipe drives a windowless host with an isolated profile.
All test requests are intercepted before network access.
"""

import base64
import contextlib
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

from latency.background import EXEC, HOST, Pipe

URL = "https://draft.test/edit"
FIXTURE = """<!doctype html><form><input type=file id=upload multiple>
<textarea id=note></textarea></form>
<script>window.changes=0;upload.onchange=()=>changes++</script>"""


@contextlib.contextmanager
def isolated_host(root, fixture=FIXTURE):
    env = {
        k: v for k, v in os.environ.items() if not k.startswith(("BROWSER_", "RUNE_"))
    }
    (root / "chromium").mkdir(exist_ok=True)
    env["BROWSER_CHROMIUM_PROFILE"] = str(root / "chromium")
    with contextlib.ExitStack() as stack:
        child_in, writer = os.pipe()
        reader, child_out = os.pipe()
        pipe = Pipe(
            stack.enter_context(os.fdopen(writer, "wb")),
            stack.enter_context(os.fdopen(reader, "rb")),
        )
        with os.fdopen(child_in) as rx, os.fdopen(child_out, "wb") as tx:
            proc = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    EXEC,
                    str(child_in),
                    str(child_out),
                    HOST,
                    "--headless",
                    "--remote-debugging-pipe",
                    "--no-first-run",
                    "--disable-extensions",
                    "--disable-background-networking",
                ],
                env=env,
                pass_fds=(rx.fileno(), tx.fileno()),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
            )
        messages = queue.Queue()

        def read():
            while line := proc.stdout.readline():
                _, event = json.loads(line)
                for kind in ("Frame", "Favicon"):
                    if kind in event:
                        width, height = event[kind]
                        proc.stdout.read(width * height * 4)
                messages.put(event)

        def wait(name):
            until = time.monotonic() + 12
            while time.monotonic() < until:
                try:
                    event = messages.get(timeout=0.25)
                except queue.Empty:
                    continue
                if name in event:
                    return event[name]
            raise TimeoutError(name)

        def send(command):
            proc.stdin.write(json.dumps([1, command]).encode() + b"\n")
            proc.stdin.flush()

        def evaluate(expression):
            reply = pipe.call(
                "Runtime.evaluate",
                pipe.page,
                returnByValue=True,
                awaitPromise=True,
                expression=expression,
            )
            if "exceptionDetails" in reply:
                raise AssertionError(reply["exceptionDetails"])
            return reply["result"].get("value")

        thread = threading.Thread(target=read, daemon=True)
        thread.start()
        try:
            send({"CreateLayer": "about:blank"})
            send({"Visible": True})
            send({"Focus": True})
            wait("Address")
            target = next(
                t
                for t in pipe.call("Target.getTargets")["targetInfos"]
                if t["type"] == "page"
            )
            pipe.page = pipe.call(
                "Target.attachToTarget", targetId=target["targetId"], flatten=True
            )["sessionId"]
            pipe.call("Page.enable", pipe.page)
            # Fetch interception works without a listening socket or real site.
            pipe.call("Fetch.enable", pipe.page, patterns=[{"urlPattern": "*"}])
            send({"Navigate": URL})
            while True:
                event = pipe.receive()
                if event.get("method") == "Fetch.requestPaused":
                    request = event["params"]
                    pipe.call(
                        "Fetch.fulfillRequest",
                        pipe.page,
                        requestId=request["requestId"],
                        responseCode=200,
                        responseHeaders=[
                            {"name": "Content-Type", "value": "text/html"}
                        ],
                        body=base64.b64encode(fixture.encode()).decode(),
                    )
                    break
            address = wait("Address")
            assert address["url"] == URL
            yield pipe, address["sequence"], send, wait, evaluate
        finally:
            proc.stdin.close()
            pipe.writer.close()
            proc.wait(timeout=15)
            thread.join(3)
            proc.stdout.close()


@unittest.skipUnless(
    os.getenv("BROWSER_LIVE_MEDIA") == "1" and sys.platform == "darwin",
    "opt-in windowless CEF integration",
)
class MediaRecovery(unittest.TestCase):
    def test_embedded_images_and_custom_editor_model(self):
        fixture = """<!doctype html><div id="rich" contenteditable></div>
          <div id="model" contenteditable></div>
          <script>
          let restored;
          model.browserSession = {version:"1",capture:()=>({body:model.textContent,thread:42}),
              restore: state => {restored=state; model.textContent=state.body;}};
          </script>"""
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            with isolated_host(root, fixture) as (pipe, seq, send, wait, evaluate):
                send({"BindDocument": [seq, {"fields": [], "panes": []}]})
                time.sleep(0.25)
                evaluate("""(async () => {
                    const c = document.createElement("canvas");
                    c.width=225;c.height=226;
                    const ctx=c.getContext("2d");
                    const pixels=ctx.createImageData(c.width,c.height);
                    for(let i=0;i<pixels.data.length;i++) pixels.data[i]=Math.random()*256;
                    ctx.putImageData(pixels,0,0);
                    const data=c.toDataURL();
                    const blob=URL.createObjectURL(await new Promise(r=>c.toBlob(r)));
                    for(const url of [data,blob]) {
                        const image=new Image(); image.src=url;
                        await image.decode();rich.append(image);
                    }
                    rich.focus();getSelection().collapse(rich,2);
                })()""")
                pipe.call("Input.insertText", pipe.page, text="caption")
                while True:
                    _, saved = wait("Document")
                    if saved["fields"][0].get("asset"):
                        break
                evaluate("model.focus()")
                pipe.call("Input.insertText", pipe.page, text="custom")
                _, saved = wait("Document")
                self.assertEqual(len(saved["fields"]), 2)
                self.assertLess(len(json.dumps(saved)), 2048)
                self.assertNotIn("blob:", json.dumps(saved))
            with isolated_host(root, fixture) as (_, seq, send, wait, evaluate):
                send({"BindDocument": [seq, saved]})
                for _ in range(80):
                    if evaluate(
                        "rich.querySelectorAll('img').length === 2 && [...rich.children].every(i=>i.complete)"
                    ):
                        break
                    time.sleep(0.05)
                self.assertEqual(
                    evaluate(
                        "[...rich.children].map(i=>[i.naturalWidth,i.naturalHeight])"
                    ),
                    [[225, 226], [225, 226]],
                )
                self.assertEqual(evaluate("rich.textContent"), "caption")
                self.assertEqual(evaluate("restored"), {"body": "custom", "thread": 42})

    @unittest.skipUnless(
        os.getenv("BROWSER_EDITOR_FIXTURE"), "requires the optional editor bundle"
    )
    def test_editor_models(self):
        bundle = Path(os.environ["BROWSER_EDITOR_FIXTURE"]).read_text()
        fixture = (
            "<!doctype html><body><script>"
            + bundle.replace("</script", "<\\/script")
            + "</script>"
        )
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            with isolated_host(root, fixture) as (pipe, seq, send, wait, evaluate):
                send({"BindDocument": [seq, {"fields": [], "panes": []}]})
                time.sleep(0.4)
                evaluate("""Quill.find(document.querySelector("#quill")).insertEmbed(
                    0,"image", document.createElement("canvas").toDataURL())""")
                for name in ["quill", "lexical", "tip"]:
                    evaluate("editors." + name + ".focus()")
                    time.sleep(0.1)
                    pipe.call("Input.insertText", pipe.page, text=name)
                    time.sleep(0.2)
                    self.assertEqual(evaluate("editors." + name + ".get()"), name)
                    _, saved = wait("Document")
                    if name == "quill" and not saved["fields"][0].get("asset"):
                        _, saved = wait("Document")
                models = [
                    json.loads(field["value"]).get("model", {}).get("id")
                    for field in saved["fields"]
                ]
                self.assertEqual(models, ["quill", "lexical", "prosemirror"])
            with isolated_host(root, fixture) as (_, seq, send, wait, evaluate):
                send({"BindDocument": [seq, saved]})
                time.sleep(0.6)
                self.assertEqual(
                    evaluate("Object.values(editors).map(e=>e.get())"),
                    ["quill", "lexical", "tip"],
                )
                self.assertTrue(
                    evaluate("""Quill.find(document.querySelector("#quill"))
                    .getContents().ops.some(op => op.insert.image?.startsWith("data:image/png"))""")
                )

    def test_file_selection_requires_browser_approval(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            selected = root / "fixture.txt"
            selected.write_text("x" * 200_000 + "END")
            with isolated_host(root) as (pipe, seq, send, wait, evaluate):
                send({"BindDocument": [seq, {"fields": [], "panes": []}]})
                time.sleep(0.3)
                doc = pipe.call("DOM.getDocument", pipe.page)["root"]
                node = pipe.call(
                    "DOM.querySelector",
                    pipe.page,
                    nodeId=doc["nodeId"],
                    selector="#upload",
                )
                pipe.call(
                    "DOM.setFileInputFiles",
                    pipe.page,
                    files=[str(selected)],
                    nodeId=node["nodeId"],
                )
                self.assertEqual(evaluate("upload.files[0].size"), 200003)
                _, saved = wait("Document")
                self.assertEqual(saved["fields"][0]["kind"], "attachment")
                self.assertNotIn(str(root), json.dumps(saved))
                self.assertLess(len(json.dumps(saved)), 1024)
            selected.unlink()
            for approve in (True, False):
                with isolated_host(root) as (_, seq, send, wait, evaluate):
                    send({"BindDocument": [seq, saved]})
                    request = wait("Attachment")
                    self.assertEqual(request["origin"], "https://draft.test")
                    self.assertEqual(evaluate("upload.files.length"), 0)
                    send({"AttachmentChoice": [request, approve]})
                    if approve:
                        for _ in range(60):
                            if evaluate("upload.files.length"):
                                break
                            time.sleep(0.05)
                        self.assertEqual(
                            evaluate("upload.files[0].name"), "fixture.txt"
                        )
                        self.assertEqual(
                            evaluate(
                                "upload.files[0].text().then(t=>[t.length,t.slice(-3)])"
                            ),
                            [200003, "END"],
                        )
                    else:
                        self.assertFalse(wait("Document")[1]["fields"])
                        self.assertEqual(evaluate("upload.files.length"), 0)
                    self.assertEqual(evaluate("changes"), 0)


if __name__ == "__main__":
    unittest.main()
