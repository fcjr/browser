"""Verify the pinned uBlock Origin releases and bundle them into the Rune executable."""
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import urllib.request
import zipfile

from build_cef import ROOT

PIN = json.loads((ROOT / "engines/ublock.json").read_text())
VERSION = PIN["version"]
RELEASES = f"https://github.com/gorhill/uBlock/releases/download/{VERSION}"
NAMES = {
    "chromium": f"uBlock0_{VERSION}.chromium.zip",
    "firefox": f"uBlock0_{VERSION}.firefox.signed.xpi",
}


def verified_archive(cache, engine):
    name = NAMES[engine]
    archive = cache / name
    if not archive.exists():
        url = f"{RELEASES}/{name}"
        print(f"Downloading {url}", flush=True)
        with urllib.request.urlopen(url, timeout=60) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != PIN[engine]:
            raise ValueError("Unexpected uBlock Origin download digest")
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            download = Path(tmp) / name
            download.write_bytes(data)
            download.replace(archive)
    data = archive.read_bytes()
    if hashlib.sha256(data).hexdigest() != PIN[engine]:
        raise ValueError(f"Invalid cached uBlock Origin archive: {archive}")
    folder = "uBlock0.chromium/" if engine == "chromium" else ""
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        manifest = json.loads(z.read(f"{folder}manifest.json"))
    if (manifest["version"] != VERSION or manifest["manifest_version"] != 2 or
            "key" in manifest or manifest["name"] != "uBlock Origin"):
        raise ValueError("Unexpected uBlock Origin manifest")
    return data


def main():
    work = Path(os.environ.get("BROWSER_MV2_DIR", ROOT / "deps/mv2")).expanduser().resolve()
    cache = work / "extensions"
    cache.mkdir(parents=True, exist_ok=True)
    output = Path(sys.argv[1])
    (output / "ublock.zip").write_bytes(verified_archive(cache, "chromium"))
    (output / "ublock.xpi").write_bytes(verified_archive(cache, "firefox"))


if __name__ == "__main__":
    main()
