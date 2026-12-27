"""Offline launcher tests. Live filter checks run through cargo ublock --test."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import ublock


class UBlockTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.cache = Path(directory.name)
        self.archive = self.cache / ublock.NAMES["chromium"]

    def test_reject_cache_tampering_before_extracting(self):
        self.archive.write_bytes(b"untrusted")
        with self.assertRaisesRegex(ValueError, "Invalid cached"):
            ublock.verified_archive(self.cache, "chromium")

    def test_only_accept_expected_manifest(self):
        for manifest_version in (2, 3):
            with zipfile.ZipFile(self.archive, "w") as z:
                z.writestr("uBlock0.chromium/manifest.json", json.dumps({
                    "name": "uBlock Origin", "version": ublock.VERSION,
                    "manifest_version": manifest_version,
                }))
            digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
            with patch.dict(ublock.PIN, chromium=digest):
                if manifest_version == 2:
                    self.assertEqual(ublock.verified_archive(self.cache, "chromium"), self.archive.read_bytes())
                else:
                    with self.assertRaisesRegex(ValueError, "manifest"):
                        ublock.verified_archive(self.cache, "chromium")


if __name__ == "__main__":
    unittest.main()
