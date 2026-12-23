import os
import tempfile
import time
import unittest
from pathlib import Path

from duplicate_finder.app import ApiError, ScanManager


class ScanManagerTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        self.manager = ScanManager()

    def tearDown(self):
        self.temp_dir.cleanup()

    def write(self, name, data):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def start_and_wait(self):
        self.manager.start([str(self.root)])
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            state = self.manager.state()
            if state["status"] == "complete":
                return state
            if state["status"] == "error":
                self.fail(state.get("error"))
            time.sleep(0.01)
        self.fail("Scan did not complete within five seconds")

    def test_scan_and_preview_are_limited_to_scanned_files(self):
        first = self.write("a.jpg", b"A" * 32)
        self.write("b.jpg", b"A" * 32)
        self.write("unique.txt", b"unique")
        outside_dir = tempfile.TemporaryDirectory()
        self.addCleanup(outside_dir.cleanup)
        outside = Path(outside_dir.name) / "outside.txt"
        outside.write_bytes(b"outside")

        state = self.start_and_wait()

        self.assertEqual(state["result"]["totalFiles"], 3)
        self.assertEqual(state["result"]["duplicateGroups"], 1)
        path, record = self.manager.preview(str(first))
        self.assertEqual(path, first)
        self.assertEqual(record["preview"], "image")
        with self.assertRaises(ApiError) as caught:
            self.manager.preview(str(outside))
        self.assertEqual(caught.exception.status, 404)

    def test_delete_keeps_selected_file_and_updates_dashboard_totals(self):
        first = self.write("a.jpg", b"A" * 32)
        keep = self.write("b.jpg", b"A" * 32)
        unique = self.write("unique.txt", b"unique")
        state = self.start_and_wait()
        group = state["result"]["groups"][0]

        response = self.manager.delete([{"groupId": group["id"], "keep": str(keep)}])

        self.assertFalse(first.exists())
        self.assertEqual(keep.read_bytes(), b"A" * 32)
        self.assertEqual(unique.read_bytes(), b"unique")
        self.assertEqual(response["freedBytes"], 32)
        self.assertEqual([item["path"] for item in response["deleted"]], [str(first)])
        self.assertEqual(response["errors"], [])
        self.assertEqual(response["result"]["totalFiles"], 2)
        self.assertEqual(response["result"]["totalBytes"], 38)
        self.assertEqual(response["result"]["duplicateGroups"], 0)
        self.assertEqual(response["result"]["reclaimableBytes"], 0)
        self.assertFalse(self.manager.state()["deleting"])
        with self.assertRaises(ApiError):
            self.manager.preview(str(first))

    def test_changed_checksum_aborts_the_entire_cleanup(self):
        first = self.write("a.jpg", b"A" * 32)
        second = self.write("b.jpg", b"A" * 32)
        third = self.write("c.txt", b"C" * 32)
        fourth = self.write("d.txt", b"C" * 32)
        state = self.start_and_wait()
        groups = {group["category"]: group for group in state["result"]["groups"]}
        original_stat = first.stat()
        first.write_bytes(b"X" * 32)
        os.utime(first, ns=(original_stat.st_atime_ns, original_stat.st_mtime_ns))

        with self.assertRaises(ApiError) as caught:
            self.manager.delete([
                {"groupId": groups["Images"]["id"], "keep": str(second)},
                {"groupId": groups["Documents"]["id"], "keep": str(third)},
            ])

        self.assertEqual(caught.exception.status, 409)
        self.assertIn("Checksum changed", caught.exception.message)
        for path in [first, second, third, fourth]:
            self.assertTrue(path.exists())
        self.assertFalse(self.manager.state()["deleting"])

    def test_keep_must_belong_to_the_group(self):
        first = self.write("a.jpg", b"A" * 32)
        second = self.write("b.jpg", b"A" * 32)
        unique = self.write("unique.txt", b"unique")
        state = self.start_and_wait()
        group = state["result"]["groups"][0]

        with self.assertRaises(ApiError) as caught:
            self.manager.delete([{"groupId": group["id"], "keep": str(unique)}])

        self.assertEqual(caught.exception.status, 400)
        self.assertTrue(first.exists())
        self.assertTrue(second.exists())
        self.assertTrue(unique.exists())

    def test_preview_rejects_a_file_replaced_by_a_symlink(self):
        first = self.write("a.jpg", b"A" * 32)
        second = self.write("b.jpg", b"A" * 32)
        self.start_and_wait()
        first.unlink()
        try:
            first.symlink_to(second)
        except (OSError, NotImplementedError) as exc:
            self.skipTest(f"Symlinks are unavailable: {exc}")

        with self.assertRaises(ApiError) as caught:
            self.manager.preview(str(first))
        self.assertEqual(caught.exception.status, 409)


if __name__ == "__main__":
    unittest.main()
