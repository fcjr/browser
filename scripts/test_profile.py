import hashlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import build_cef as builder


class ProfileTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        build = self.root / "chrome/build"
        build.mkdir(parents=True)
        self.pin = {"name": "chrome-mac-arm.profdata", "sha256": hashlib.sha256(b"training").hexdigest()}
        (build / "mac-arm.pgo.txt").write_text(self.pin["name"] + "\n")
        self.cached = build / "pgo_profiles" / self.pin["name"]

    def test_platform(self):
        for platform, cpu, expected in [
            ("darwin", "arm64", True), ("darwin", "x64", False),
            ("linux", "arm64", False), ("win32", "arm64", False)
        ]:
            with patch.object(builder.sys, "platform", platform), patch.object(builder, "CPU", cpu):
                self.assertEqual(bool(builder.mac_profile()), expected)

    def test_revision_mismatch(self):
        with patch("urllib.request.urlopen") as fetch:
            with self.assertRaisesRegex(ValueError, "disagree"):
                builder.ensure_profile(self.root, dict(self.pin, name="different.profdata"))
            fetch.assert_not_called()

    def test_profile_download_reuse_and_recovery(self):
        with patch("urllib.request.urlopen", return_value=io.BytesIO(b"training")) as fetch:
            builder.ensure_profile(self.root, self.pin)
            builder.ensure_profile(self.root, self.pin)
            fetch.assert_called_once()
        self.cached.write_bytes(b"corrupt")
        with patch("urllib.request.urlopen", return_value=io.BytesIO(b"bad")):
            with self.assertRaisesRegex(ValueError, "checksum"):
                builder.ensure_profile(self.root, self.pin)
        self.assertEqual(self.cached.read_bytes(), b"corrupt")
        with patch("urllib.request.urlopen", return_value=io.BytesIO(b"training")):
            builder.ensure_profile(self.root, self.pin)
        self.assertEqual(self.cached.read_bytes(), b"training")
