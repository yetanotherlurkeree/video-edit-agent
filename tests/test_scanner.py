import hashlib
import tempfile
import threading
import unittest
from pathlib import Path

from duplicate_finder.scanner import (
    ScanCancelled,
    ScanValidationError,
    normalize_roots,
    scan_duplicates,
)


class ScannerTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)

    def tearDown(self):
        self.temp_dir.cleanup()

    def write(self, relative, data):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def scan(self, include_hidden=False, progress=None, cancel_event=None):
        return scan_duplicates(
            [str(self.root)],
            "test-scan",
            include_hidden=include_hidden,
            progress=progress,
            cancel_event=cancel_event,
        )

    def test_exact_duplicates_use_size_type_and_sha256(self):
        original = self.write("a/original.jpg", b"A" * 64)
        copy = self.write("b/copy.jpeg", b"A" * 64)
        self.write("c/different.jpg", b"B" * 64)
        self.write("d/same-bytes.txt", b"A" * 64)
        self.write("unique.bin", b"unique")
        phases = []

        result, records = self.scan(progress=phases.append)

        self.assertEqual(result["totalFiles"], 5)
        self.assertEqual(result["totalBytes"], 64 * 4 + 6)
        self.assertEqual(result["duplicateGroups"], 1)
        self.assertEqual(result["duplicateFiles"], 2)
        self.assertEqual(result["redundantFiles"], 1)
        self.assertEqual(result["duplicateBytes"], 128)
        self.assertEqual(result["reclaimableBytes"], 64)
        self.assertEqual(len(records), 5)

        group = result["groups"][0]
        self.assertEqual(group["category"], "Images")
        self.assertEqual(group["checksum"], hashlib.sha256(b"A" * 64).hexdigest())
        self.assertEqual([file["path"] for file in group["files"]], sorted([str(original), str(copy)]))
        self.assertNotIn(str(self.root / "d/same-bytes.txt"), [file["path"] for file in group["files"]])

        images = next(item for item in result["byType"] if item["category"] == "Images")
        self.assertEqual(images["fileCount"], 3)
        self.assertEqual(images["totalBytes"], 192)
        self.assertEqual(images["reclaimableBytes"], 64)
        self.assertEqual(phases[0]["phase"], "discovering")
        self.assertTrue(phases[0]["indeterminate"])
        hashing = next(item for item in phases if item["phase"] == "hashing")
        self.assertEqual(hashing["total"], 3)
        self.assertEqual(phases[-1]["status"], "complete")
        self.assertEqual(phases[-1]["percent"], 100)

    def test_hidden_files_are_optional_and_symlinks_are_skipped(self):
        visible = self.write("visible.jpg", b"same")
        self.write("visible-copy.jpg", b"same")
        self.write(".hidden.jpg", b"same")
        self.write(".secret/inside.jpg", b"same")
        try:
            (self.root / "link.jpg").symlink_to(visible)
        except (OSError, NotImplementedError):
            pass

        result, _ = self.scan()
        self.assertEqual(result["totalFiles"], 2)
        self.assertEqual(result["groups"][0]["copyCount"], 2)

        included, _ = self.scan(include_hidden=True)
        self.assertEqual(included["totalFiles"], 4)
        self.assertEqual(included["groups"][0]["copyCount"], 4)
        self.assertNotIn(str(self.root / "link.jpg"), [file["path"] for file in included["groups"][0]["files"]])

    def test_no_candidates_still_completes_with_accurate_totals(self):
        self.write("one.txt", b"one")
        self.write("two.txt", b"two!!")
        phases = []

        result, _ = self.scan(progress=phases.append)

        self.assertEqual(result["totalFiles"], 2)
        self.assertEqual(result["totalBytes"], 8)
        self.assertEqual(result["groups"], [])
        self.assertEqual(result["reclaimableBytes"], 0)
        hashing = next(item for item in phases if item["phase"] == "hashing")
        self.assertEqual(hashing["total"], 0)
        self.assertEqual(hashing["percent"], 100)

    def test_overlapping_roots_are_rejected(self):
        nested = self.root / "nested"
        nested.mkdir()
        with self.assertRaisesRegex(ScanValidationError, "must not overlap"):
            normalize_roots([str(self.root), str(nested)])
        with self.assertRaisesRegex(ScanValidationError, "must not overlap"):
            normalize_roots([str(self.root), str(self.root)])

    def test_cancel_event_stops_before_reading_files(self):
        self.write("file.jpg", b"data")
        cancel_event = threading.Event()
        cancel_event.set()
        with self.assertRaises(ScanCancelled):
            self.scan(cancel_event=cancel_event)


if __name__ == "__main__":
    unittest.main()
