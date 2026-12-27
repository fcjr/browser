"""Build the pinned CEF release with the browser's MV2 patch, then run its tests."""
import argparse
import ast
import base64
import hashlib
import json
import mmap
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
ENGINES = ROOT / "engines"
PIN = json.loads((ENGINES / "chromium.json").read_text())
VERSION = PIN["cef_version"].split("+chromium-")[1]
BRANCH = VERSION.split(".")[2]
PATCHES = [ENGINES / p for p in PIN["mv2"]["patches"]]
CEF_PATCHES = [ENGINES / p for p in PIN["mv2"]["cef_patches"]]
CHROMIUM = "https://chromium.googlesource.com/chromium/src"
CEF = "https://github.com/chromiumembedded/cef.git"
DEPOT = "https://chromium.googlesource.com/chromium/tools/depot_tools.git"
CPU = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "x64", "amd64": "x64"}.get(
    platform.machine().lower())
CONFIG = f"Release_GN_{CPU}"
LIBRARY = {
    "darwin": "Chromium Embedded Framework.framework/Chromium Embedded Framework",
    "linux": "libcef.so",
    "win32": "libcef.dll",
}
GIB = 1024 ** 3
KEEP_SDKS = 2


def run(cwd, *args):
    print("+", *args, flush=True)
    subprocess.run(args, cwd=cwd, check=True)


def output(cwd, *args):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def digest(path, algorithm="sha256"):
    h = hashlib.new(algorithm)
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def recipe():
    return {
        "pin": PIN, "platform": sys.platform, "cpu": CPU,
        "patches": [digest(p) for p in PATCHES],
        "cef_patches": [digest(p) for p in CEF_PATCHES],
        "builder": digest(Path(__file__)),
    }


def verify_head(directory, revision):
    actual = output(directory, "git", "rev-parse", "HEAD")
    if actual != revision:
        raise ValueError(f"{directory}: expected {revision}, found {actual}. Use a fresh BROWSER_MV2_DIR.")


def checkout(directory, url, revision):
    # CEF computes its version from branch history, so keep the complete refs.
    if not directory.exists():
        with tempfile.TemporaryDirectory(dir=directory.parent) as tmp:
            clone = Path(tmp) / "clone"
            run(directory.parent, "git", "clone", "--no-checkout", url, clone)
            run(clone, "git", "checkout", "--detach", revision)
            clone.rename(directory)
    verify_head(directory, revision)
    run(directory, "git", "diff", "--quiet", "HEAD", "--")


def apply_patches(src, patches, during=None):
    """Bring the tree to the whole stack, whatever part of it is already applied.

    Later patches build on earlier ones and on CEF's own, so `during` runs with
    all of them removed."""
    names = {line.split("\t")[2] for patch in patches
             for line in output(src, "git", "apply", "--numstat", patch).splitlines()}

    def read(root):
        return {name: (root / name).read_bytes() for name in names if (root / name).exists()}

    def write(root, files):
        # An unchanged file keeps its time, so an incremental build stays small.
        old = read(root)
        for name in names:
            if name not in files:
                (root / name).unlink(missing_ok=True)
            elif files[name] != old.get(name):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_bytes(files[name])

    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(tmp)
        run(tree, "git", "init", "-q")
        before = read(src)
        times = {name: (src / name).stat().st_mtime_ns for name in before}
        write(tree, before)
        for patch in reversed(patches):
            subprocess.run(["git", "apply", "--reverse", str(patch)], cwd=tree,
                           stderr=subprocess.DEVNULL)
        if during:
            write(src, read(tree))
            during()
            write(tree, read(src))
        for patch in patches:
            run(tree, "git", "apply", patch)
        after = read(tree)
        write(src, after)
        for name, data in after.items():
            if data == before.get(name):
                os.utime(src / name, ns=(times[name], times[name]))


def mac_profile():
    if sys.platform == "darwin" and CPU == "arm64":
        return PIN["mv2"]["mac_arm64_pgo"]
    return None


def ensure_profile(src, pin):
    # GN looks up the file named by the checked-out Chromium revision.
    build = src / "chrome/build"
    name = pin["name"]
    if (Path(name).name != name or not name.endswith(".profdata") or
            (build / "mac-arm.pgo.txt").read_text().strip() != name):
        raise ValueError("Chromium revision and pinned Apple Silicon PGO profile disagree")
    cache = build / "pgo_profiles"
    cache.mkdir(exist_ok=True)
    path = cache / name
    if path.is_file() and digest(path) == pin["sha256"]:
        return
    url = "https://storage.googleapis.com/chromium-optimization-profiles/pgo_profiles/" + name
    with tempfile.TemporaryDirectory(dir=cache) as tmp:
        download = Path(tmp) / name
        with urllib.request.urlopen(url, timeout=120) as response, download.open("wb") as out:
            shutil.copyfileobj(response, out)
        if digest(download) != pin["sha256"]:
            raise ValueError("Unexpected Chromium PGO profile checksum")
        download.replace(path)


def prepare(work):
    depot = work / "depot_tools"
    cef = work / "cef"
    checkout(depot, DEPOT, PIN["depot_tools_revision"])
    checkout(cef, CEF, PIN["cef_revision"])
    compat = ast.literal_eval((cef / "CHROMIUM_BUILD_COMPATIBILITY.txt").read_text())
    if (compat["chromium_checkout"] != f"refs/tags/{VERSION}" or
            compat["depot_tools_checkout"] != PIN["depot_tools_revision"]):
        raise ValueError("Pinned CEF, Chromium and depot_tools disagree")
    defines = PIN["mv2"]["gn_defines"]
    if mac_profile():
        # Only Clang uses this profile. Keep V8's separate builtins training
        # disabled, as in the normal CEF build.
        defines = [flag for flag in defines if not flag.startswith("chrome_pgo_phase=")]
        defines.extend(["chrome_pgo_phase=2", "v8_enable_builtins_optimization=false"])
    os.environ.update(
        PATH=str(depot) + os.pathsep + os.environ["PATH"],
        DEPOT_TOOLS_UPDATE="0", DEPOT_TOOLS_WIN_TOOLCHAIN="0", DEPOT_TOOLS_METRICS="0",
        GN_DEFINES=" ".join(defines), GN_OUT_CONFIGS=CONFIG,
        CEF_ARCHIVE_FORMAT="tar.gz", PYTHONDONTWRITEBYTECODE="1",
    )
    if sys.platform == "win32":
        run(depot, "cmd.exe", "/c", "call", r"bootstrap\win_tools.bat")
    else:
        # GN and autoninja use this interpreter even when gclient's vpython
        # environment is already installed. Keep depot_tools itself pinned.
        if not (depot / "python3_bin_reldir.txt").is_file():
            run(depot, "bash", "-ec", "source ./bootstrap_python3 && bootstrap_python3")
        run(depot, depot / "python-bin/python3", "--version")


def probe(work):
    """Use actual upstream inputs without creating a partial gclient checkout."""
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        src = Path(tmp)
        run(src, "git", "init", "-q")
        for name in ("extensions/browser/manifest_v2_util.cc",
                     "chrome/browser/extensions/api/tabs/tabs_api.cc",
                     "cc/scheduler/scheduler.cc", "cc/raster/gpu_raster_buffer_provider.cc",
                     "cc/raster/gpu_raster_buffer_provider.h",
                     "components/viz/service/display_embedder/skia_output_device_buffer_queue.cc",
                     "cc/layers/picture_layer_impl.cc", "cc/layers/picture_layer_impl.h",
                     "cc/layers/tile_size_calculator.cc",
                     "cc/cc.gni", "skia/BUILD.gn",
                     "gpu/command_buffer/client/raster_implementation.cc",
                     "third_party/blink/renderer/core/BUILD.gn",
                     "third_party/blink/renderer/core/editing/finder/text_finder.cc",
                     "third_party/blink/renderer/core/svg/svg_path_byte_stream_builder.cc",
                     "third_party/blink/renderer/core/svg/svg_parser_utilities.cc",
                     "cc/tiles/raster_tile_priority_queue_all.cc",
                     "cc/tiles/raster_tile_priority_queue_required.cc",
                     "ui/accelerated_widget_mac/ca_renderer_layer_tree.mm",
                     "chrome/browser/extensions/api/runtime/chrome_runtime_api_delegate.cc",
                     "chrome/browser/extensions/api/tabs/tabs_api.h",
                     "chrome/browser/extensions/api/tabs/tabs_event_router.cc",
                     "chrome/browser/extensions/api/tabs/tabs_event_router.h",
                     "chrome/browser/extensions/api/tabs/windows_api.cc",
                     "chrome/browser/extensions/api/tabs/windows_api.h",
                     "chrome/browser/extensions/chrome_extension_host_delegate.cc",
                     "chrome/browser/extensions/chrome_extensions_browser_client.cc",
                     "chrome/browser/extensions/extension_tab_util.cc",
                     "extensions/browser/api/permissions/permissions_api.cc",
                     "chrome/browser/extensions/api/tabs/tabs_windows_api.cc",
                     "chrome/browser/extensions/chrome_extension_function_details.cc",
                     "extensions/browser/events/lazy_event_dispatch_util.cc",
                     "cc/tiles/tile_manager.cc", "chrome/VERSION"):
            url = f"{CHROMIUM}/+/{PIN['chromium_revision']}/{name}?format=TEXT"
            path = src / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with urllib.request.urlopen(url, timeout=45) as response:
                path.write_bytes(base64.b64decode(response.read()))
        version = ".".join(line.split("=")[1] for line in
                           (src / "chrome/VERSION").read_text().splitlines())
        if version != VERSION:
            raise ValueError(f"Unexpected Chromium version {version}")
        # The extension patch builds on CEF's own changes to these files.
        run(src, "git", "apply", "-p0",
            "--include=chrome/browser/extensions/api/tabs/tabs_api.cc",
            "--include=chrome/browser/extensions/extension_tab_util.cc",
            work / "cef/patch/patches/chrome_browser_extensions.patch")
        apply_patches(src, PATCHES)
        cef = src / "cef"
        shutil.copytree(work / "cef", cef, ignore=shutil.ignore_patterns(".git"))
        run(cef, "git", "init", "-q")
        apply_patches(cef, CEF_PATCHES)
        if sys.platform != "linux":  # Linux GN also requires the checkout's sysroot.
            run(work / "cef/tools", sys.executable, "-c",
                "import gn_args; print(gn_args.GetAllPlatformConfigs({}).keys())")
        output(work, shutil.which("gclient") or "gclient", "help", "sync")
        print(f"Checked CEF {PIN['cef_version']}, gclient and patch applicability.")


def sync(work):
    chromium = work / "chromium"
    src = chromium / "src"
    chromium.mkdir(exist_ok=True)
    ready = work / "synced"
    if (src / ".git").exists():
        verify_head(src, PIN["chromium_revision"])
    if not ready.exists():
        # Use a dedicated unmanaged solution so gclient never advances our pin.
        solution = dict(name="src", managed=False, url=CHROMIUM + ".git",
                        custom_vars=dict(checkout_pgo_profiles=False))
        config = chromium / ".gclient"
        contents = f"solutions = [{solution!r}]\n"
        if config.exists() and config.read_text() != contents:
            raise ValueError(f"Unrecognized gclient configuration at {config}")
        config.write_text(contents)
        gclient = shutil.which("gclient") or "gclient"
        run(chromium, gclient, "sync", "--nohooks", "--no-history",
            "--revision", "src@" + PIN["chromium_revision"])
        verify_head(src, PIN["chromium_revision"])
        if not (src / "cef").exists():
            shutil.copytree(work / "cef", src / "cef", symlinks=True)
        verify_head(src / "cef", PIN["cef_revision"])
        # CEF's toolchain patch has to precede the Chromium hooks.
        run(src / "cef", sys.executable, "tools/patcher.py", "--patch-file", "runhooks")
        run(chromium, gclient, "runhooks")
        ready.write_text(PIN["chromium_revision"])
    verify_head(src, PIN["chromium_revision"])
    verify_head(src / "cef", PIN["cef_revision"])
    return src


def compile_cef(work, dest, jobs):
    src = sync(work)
    if profile := mac_profile():
        ensure_profile(src, profile)
    cef = src / "cef"
    apply_patches(cef, CEF_PATCHES)
    # The upstream hook applies CEF patches and writes GN and Ninja files.
    apply_patches(src, PATCHES, during=lambda: run(cef, sys.executable, "tools/gclient_hook.py"))
    targets = {"darwin": ["cefclient"], "linux": ["cefclient", "chrome_sandbox"],
               "win32": ["cefclient", "bootstrap", "bootstrapc"]}[sys.platform]
    run(src, shutil.which("autoninja") or "autoninja", "-C", "out/" + CONFIG,
        *(["-j", str(jobs)] if jobs else []), *targets)
    run(cef / "tools", sys.executable, "make_distrib.py", "--output-dir=" + str(dest),
        "--allow-partial", "--ninja-build", f"--{CPU}-build", "--minimal",
        "--no-symbols", "--no-docs")
    archives = list(dest.glob("cef_binary_*_minimal.tar.gz"))
    if len(archives) != 1:
        raise ValueError(f"Expected one CEF minimal distribution at {dest}")
    return archives[0]


def stage(archive, sdk):
    # Match download-cef's SDK layout without touching its stock cache.
    dist = archive.parent / archive.name.removesuffix(".tar.gz")
    (dist / "Release").rename(sdk)
    for item in ("CMakeLists.txt", "cmake", "include", "libcef_dll", "CREDITS.html", "LICENSE.txt"):
        if item != "LICENSE.txt" or (dist / item).exists():
            (dist / item).rename(sdk / item)
    if sys.platform != "darwin":
        for resource in (dist / "Resources").iterdir():
            resource.rename(sdk / resource.name)
    # The CEF Rust dependency reads the version from this archive metadata.
    (sdk / "archive.json").write_text(json.dumps({
        "type": "minimal", "name": archive.name, "sha1": digest(archive, "sha1"),
    }))
    binary = sdk / LIBRARY[sys.platform]
    with binary.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as image:
        if image.find(b"browser-enable-mv2") < 0:
            raise ValueError(f"MV2 switch missing from {binary}")
    (sdk / "browser-build.json").write_text(json.dumps({
        "recipe": recipe(), "runtime_sha256": digest(binary),
    }, indent=2))


def validate(sdk):
    record = json.loads((sdk / "browser-build.json").read_text())
    if record["recipe"] != recipe():
        raise ValueError(f"Wrong local build recipe at {sdk}")
    if digest(sdk / LIBRARY[sys.platform]) != record["runtime_sha256"]:
        raise ValueError(f"Changed runtime at {sdk}")


def prune(sdk):
    """Keep the SDK in use and the newest others. Ignore anything we didn't stage."""
    records = [p for p in sdk.parent.glob("*/browser-build.json") if p.parent != sdk]
    records.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    for record in records[KEEP_SDKS - 1:]:
        old = record.parent
        try:
            # Move it first, so an interrupted delete can't leave a partial SDK.
            with tempfile.TemporaryDirectory(dir=sdk.parent) as tmp:
                old.rename(Path(tmp) / old.name)
            print(f"Removed old SDK {old.name}", flush=True)
        except OSError as exc:
            print(f"Cannot remove old SDK {old.name}: {exc}", file=sys.stderr)


def build_browser(root, sdk, args):
    # Use a separate Cargo output tree, including the macOS development bundle.
    target = root / "target"
    os.environ.update(CEF_PATH=str(sdk), BROWSER_MV2_SDK=str(sdk),
                      CARGO_TARGET_DIR=str(target))
    cargo = os.environ.get("CARGO", "cargo")
    if args.host_only:
        run(ROOT, cargo, "build", "--locked", "-p", "chromium-host",
            *(["--release"] if args.release else []))
        return
    run(ROOT, cargo, "build", "--locked", "-p", "chromium-host", "-p", "browser")
    run(ROOT, cargo, "test", "--locked", "-p", "browser", "chrome_extensions_in_two_tabs",
        "--", "--ignored", "--nocapture")
    print("Verified MV3 and MV2. Browser:", target / "debug" / (
        "browser.exe" if sys.platform == "win32" else "browser"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host-only", action="store_true", help="build only the patched engine for the Rune app")
    parser.add_argument("--release", action="store_true", help="use a release host with --host-only")
    parser.add_argument("--check", action="store_true", help="check tools, pins and patch only")
    parser.add_argument("-j", "--jobs", type=int, help="parallel Chromium compile jobs")
    args = parser.parse_args()
    if args.jobs is not None and args.jobs < 1:
        parser.error("jobs must be positive")
    if sys.platform not in LIBRARY or CPU is None:
        parser.error("Unsupported native platform")
    root = Path(os.environ.get("BROWSER_MV2_DIR", ROOT / "deps/mv2")).expanduser().resolve()
    if any(c.isspace() for c in str(root)):
        parser.error("Chromium requires a build path without spaces. Set BROWSER_MV2_DIR.")
    root.mkdir(parents=True, exist_ok=True)
    with (root / ".build.lock").open("a+b") as lock:
        if sys.platform == "win32":
            import msvcrt
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        build(root, args)


def sdk_key():
    return hashlib.sha256(json.dumps(recipe(), sort_keys=True).encode()).hexdigest()[:20]


def build(root, args):
    work = root / BRANCH
    work.mkdir(exist_ok=True)
    key = sdk_key()
    sdk = root / "sdk" / key
    print(f"MV2 build {key} in {root}", flush=True)
    if args.check:
        prepare(work)
        probe(work)
        return
    if not sdk.exists():
        free = shutil.disk_usage(work).free / GIB
        if free < 100 and not (work / "chromium/src/DEPS").exists():
            raise ValueError(f"Only {free:.1f} GiB available at {work}. A fresh Chromium checkout "
                             "and build need a larger volume. Set BROWSER_MV2_DIR.")
        original_env = os.environ.copy()
        try:
            prepare(work)
            sdk.parent.mkdir(exist_ok=True)
            with tempfile.TemporaryDirectory(dir=sdk.parent) as tmp:
                stage(compile_cef(work, Path(tmp), args.jobs), Path(tmp) / "sdk")
                (Path(tmp) / "sdk").rename(sdk)
        finally:
            os.environ.clear()
            os.environ.update(original_env)
    validate(sdk)
    build_browser(root, sdk, args)
    prune(sdk)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit(f"MV2 build failed: {exc}")
