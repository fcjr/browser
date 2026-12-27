"""Offline checks for the MV2 builder. No Chromium checkout or compiler needed."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import build_cef as builder


class BuildTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_patch_retry_and_drift(self):
        builder.run(self.root, "git", "init", "-q")
        source = self.root / "source"
        source.write_text("old\n")
        change = self.root / "change.patch"
        change.write_text("--- a/source\n+++ b/source\n@@ -1 +1 @@\n-old\n+new\n")
        for _ in range(2):
            builder.apply_patches(self.root, [change])
            self.assertEqual(source.read_text(), "new\n")
        source.write_text("unrelated\n")
        with self.assertRaises(subprocess.CalledProcessError):
            builder.apply_patches(self.root, [change])
        self.assertEqual(source.read_text(), "unrelated\n")

    def test_reject_stock_and_modified_artifacts(self):
        binary = self.root / builder.LIBRARY[builder.sys.platform]
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(b"fixture")
        with self.assertRaises(FileNotFoundError):
            builder.validate(self.root)
        record = {"recipe": builder.recipe(), "runtime_sha256": builder.digest(binary)}
        (self.root / "browser-build.json").write_text(json.dumps(record))
        builder.validate(self.root)
        change = self.root / "change.patch"
        change.write_text("changed")
        with patch.object(builder, "PATCHES", [change]), self.assertRaisesRegex(
            ValueError, "recipe"
        ):
            builder.validate(self.root)
        binary.write_bytes(b"corrupt")
        with self.assertRaisesRegex(ValueError, "Changed runtime"):
            builder.validate(self.root)

    def test_prune_keeps_the_current_and_newest_other_sdk(self):
        for age, name in enumerate(["newest", "newer", "current", "oldest"]):
            record = self.root / name / "browser-build.json"
            record.parent.mkdir()
            record.write_text("{}")
            os.utime(record, (1000 - age, 1000 - age))
        (self.root / "unknown").mkdir()
        for _ in range(2):
            builder.prune(self.root / "current")
            self.assertEqual({p.name for p in self.root.iterdir()},
                             {"newest", "current", "unknown"})


if __name__ == "__main__":
    unittest.main()
