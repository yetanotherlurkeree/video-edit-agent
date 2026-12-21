import json
import tempfile
import threading
import time
import unittest
from pathlib import Path
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from duplicate_finder.app import DuplicateFinderServer, ScanManager


class HttpTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        self.manager = ScanManager()
        self.server = DuplicateFinderServer(("127.0.0.1", 0), self.manager)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.base_url = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)
        self.temp_dir.cleanup()

    def request(self, path, method="GET", payload=None, token=None, headers=None):
        request_headers = dict(headers or {})
        data = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            request_headers["Content-Type"] = "application/json"
        if token is not None:
            request_headers["X-DupeScope-Token"] = token
        request = Request(self.base_url + path, data=data, headers=request_headers, method=method)
        try:
            with urlopen(request, timeout=3) as response:
                return response.status, response.headers, response.read()
        except HTTPError as error:
            return error.code, error.headers, error.read()

    def wait_for_scan(self):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            status, _, body = self.request("/api/state")
            self.assertEqual(status, 200)
            state = json.loads(body)
            if state["status"] == "complete":
                return state
            if state["status"] == "error":
                self.fail(state.get("error"))
            time.sleep(0.01)
        self.fail("Scan did not complete within five seconds")

    def test_static_config_scan_preview_and_delete_flow(self):
        first = self.root / "a.jpg"
        keep = self.root / "b.jpg"
        first.write_bytes(b"0123456789abcdef")
        keep.write_bytes(b"0123456789abcdef")

        status, headers, body = self.request("/")
        self.assertEqual(status, 200)
        self.assertIn(b"DupeScope", body)
        self.assertEqual(headers["X-Frame-Options"], "DENY")

        status, _, body = self.request("/api/config")
        self.assertEqual(status, 200)
        token = json.loads(body)["csrfToken"]
        self.assertTrue(token)

        status, _, _ = self.request("/api/scan", "POST", {"roots": [str(self.root)]})
        self.assertEqual(status, 403)
        self.assertTrue(first.exists())

        status, _, body = self.request(
            "/api/scan", "POST", {"roots": [str(self.root)]}, token=token
        )
        self.assertEqual(status, 202)
        state = self.wait_for_scan()
        group = state["result"]["groups"][0]

        query = urlencode({"path": str(first), "token": token})
        status, headers, body = self.request(
            f"/api/preview?{query}", headers={"Range": "bytes=2-5"}
        )
        self.assertEqual(status, 200)
        self.assertEqual(body, b"0123456789abcdef")
        self.assertEqual(headers["X-Frame-Options"], "SAMEORIGIN")

        status, _, _ = self.request(f"/api/preview?{urlencode({'path': str(first), 'token': 'wrong'})}")
        self.assertEqual(status, 403)

        status, _, body = self.request(
            "/api/delete",
            "POST",
            {"decisions": [{"groupId": group["id"], "keep": str(keep)}]},
            token=token,
        )
        self.assertEqual(status, 200)
        response = json.loads(body)
        self.assertEqual(response["freedBytes"], 16)
        self.assertFalse(first.exists())
        self.assertTrue(keep.exists())
        self.assertEqual(response["result"]["duplicateGroups"], 0)

    def test_audio_range_and_text_preview_limits(self):
        audio_data = b"0123456789abcdef"
        (self.root / "a.mp3").write_bytes(audio_data)
        (self.root / "b.mp3").write_bytes(audio_data)
        text_data = b"x" * (256 * 1024 + 20)
        (self.root / "a.txt").write_bytes(text_data)
        (self.root / "b.txt").write_bytes(text_data)
        _, _, body = self.request("/api/config")
        token = json.loads(body)["csrfToken"]
        self.request("/api/scan", "POST", {"roots": [str(self.root)]}, token=token)
        self.wait_for_scan()

        audio_query = urlencode({"path": str(self.root / "a.mp3"), "token": token})
        status, headers, body = self.request(
            f"/api/preview?{audio_query}", headers={"Range": "bytes=2-5"}
        )
        self.assertEqual(status, 206)
        self.assertEqual(body, b"2345")
        self.assertEqual(headers["Content-Range"], "bytes 2-5/16")
        self.assertEqual(headers["Content-Length"], "4")

        text_query = urlencode({"path": str(self.root / "a.txt"), "token": token})
        status, headers, body = self.request(f"/api/preview?{text_query}")
        self.assertEqual(status, 200)
        self.assertEqual(len(body), 256 * 1024)
        self.assertEqual(headers["X-Preview-Truncated"], "true")

    def test_invalid_host_and_preview_token_are_rejected(self):
        status, _, _ = self.request("/api/state", headers={"Host": "example.com"})
        self.assertEqual(status, 403)
        status, _, _ = self.request("/api/preview?path=%2Ftmp%2Ffile&token=wrong")
        self.assertEqual(status, 403)


if __name__ == "__main__":
    unittest.main()
