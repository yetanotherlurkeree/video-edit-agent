from __future__ import annotations

import json
import mimetypes
import os
import secrets
import stat
import threading
import uuid
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlsplit

from .scanner import (
    ScanCancelled,
    ScanValidationError,
    build_result,
    checksum_file,
    normalize_roots,
    scan_duplicates,
    utc_now,
)


MAX_REQUEST_BYTES = 1024 * 1024
MAX_TEXT_PREVIEW_BYTES = 256 * 1024


class ApiError(Exception):
    def __init__(self, status: int, message: str):
        super().__init__(message)
        self.status = status
        self.message = message


class ScanManager:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._state: dict[str, Any] = {"status": "idle", "deleting": False}
        self._result: dict[str, Any] | None = None
        self._records: list[dict[str, Any]] = []
        self._records_by_path: dict[str, dict[str, Any]] = {}
        self._cancel_event = threading.Event()
        self._scan_id: str | None = None

    def start(self, root_values: list[str], include_hidden: bool = False) -> dict[str, Any]:
        roots = normalize_roots(root_values)
        with self._lock:
            if self._state["status"] in {"discovering", "hashing"} or self._state.get("deleting"):
                raise ScanValidationError("Wait for the current operation to finish.")

            scan_id = uuid.uuid4().hex
            self._scan_id = scan_id
            self._cancel_event = threading.Event()
            self._result = None
            self._records = []
            self._records_by_path = {}
            self._state = {
                "status": "discovering",
                "deleting": False,
                "scanId": scan_id,
                "roots": roots,
                "includeHidden": include_hidden,
                "progress": {
                    "phase": "discovering",
                    "percent": 0,
                    "indeterminate": True,
                    "scanned": 0,
                    "message": "Preparing scan…",
                },
            }
            thread = threading.Thread(
                target=self._run_scan,
                args=(scan_id, roots, include_hidden, self._cancel_event),
                name=f"duplicate-scan-{scan_id[:8]}",
                daemon=True,
            )
            thread.start()
            return self.state()

    def _run_scan(
        self,
        scan_id: str,
        roots: list[str],
        include_hidden: bool,
        cancel_event: threading.Event,
    ) -> None:
        try:
            result, records = scan_duplicates(
                roots,
                scan_id,
                include_hidden=include_hidden,
                progress=lambda payload: self._update_progress(scan_id, payload),
                cancel_event=cancel_event,
            )
        except ScanCancelled:
            with self._lock:
                if self._scan_id == scan_id:
                    self._state = {
                        **self._state,
                        "status": "cancelled",
                        "deleting": False,
                        "progress": {
                            "phase": "cancelled",
                            "percent": 0,
                            "indeterminate": False,
                            "message": "Scan cancelled. No files were changed.",
                        },
                    }
            return
        except Exception as exc:
            with self._lock:
                if self._scan_id == scan_id:
                    self._state = {
                        **self._state,
                        "status": "error",
                        "deleting": False,
                        "error": str(exc) or "The scan could not be completed.",
                    }
            return

        with self._lock:
            if self._scan_id != scan_id:
                return
            self._result = result
            self._records = records
            self._records_by_path = {record["path"]: record for record in records}
            self._state = {
                **self._state,
                "status": "complete",
                "deleting": False,
                "progress": {
                    "phase": "complete",
                    "percent": 100,
                    "indeterminate": False,
                    "scanned": result["totalFiles"],
                    "message": "Scan complete.",
                },
                "error": None,
            }

    def _update_progress(self, scan_id: str, payload: dict[str, Any]) -> None:
        if payload.get("status") == "complete":
            return
        with self._lock:
            if self._scan_id != scan_id or self._state["status"] not in {"discovering", "hashing"}:
                return
            self._state = {
                **self._state,
                "status": payload.get("status", self._state["status"]),
                "progress": payload,
            }

    def cancel(self) -> dict[str, Any]:
        with self._lock:
            if self._state["status"] in {"discovering", "hashing"}:
                self._cancel_event.set()
                self._state = {
                    **self._state,
                    "progress": {
                        **self._state.get("progress", {}),
                        "message": "Cancelling safely…",
                    },
                }
            return self.state()

    def state(self) -> dict[str, Any]:
        with self._lock:
            return {**self._state, "result": self._result}

    def preview(self, path_value: str) -> tuple[Path, dict[str, Any]]:
        if not isinstance(path_value, str) or not path_value:
            raise ApiError(400, "A file path is required.")
        path = Path(path_value).expanduser().absolute()
        with self._lock:
            record = self._records_by_path.get(str(path))
            roots = list(self._result.get("roots", [])) if self._result else []
        if record is None:
            raise ApiError(404, "Preview is limited to files from the latest scan.")
        self._assert_safe_path(path, record, roots, verify_checksum=False)
        return path, record

    def _assert_safe_path(
        self,
        path: Path,
        record: dict[str, Any],
        roots: list[str],
        verify_checksum: bool,
        expected_checksum: str | None = None,
    ) -> None:
        try:
            info = path.lstat()
            resolved = path.resolve(strict=True)
        except OSError as exc:
            raise ApiError(409, f"File is no longer available: {path.name}") from exc
        if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode) or resolved != path:
            raise ApiError(409, f"File changed or became a link: {path.name}")
        if not any(resolved == Path(root) or Path(root) in resolved.parents for root in roots):
            raise ApiError(403, "File is outside the scanned folders.")
        if info.st_size != record["size"] or info.st_mtime_ns != record["modifiedNs"]:
            raise ApiError(409, f"File changed after the scan: {path.name}")
        if verify_checksum:
            try:
                actual = checksum_file(str(path))
            except OSError as exc:
                raise ApiError(409, f"Could not reverify {path.name}: {exc}") from exc
            if actual != expected_checksum:
                raise ApiError(409, f"Checksum changed after the scan: {path.name}")

    def delete(self, decisions: Any) -> dict[str, Any]:
        if not isinstance(decisions, list) or not decisions:
            raise ApiError(400, "Choose at least one duplicate group to clean.")
        if len(decisions) > 1000:
            raise ApiError(400, "Clean at most 1,000 groups at a time.")

        with self._lock:
            if self._state["status"] != "complete" or not self._result:
                raise ApiError(409, "Complete a scan before deleting duplicates.")
            if self._state.get("deleting"):
                raise ApiError(409, "A cleanup is already running.")
            self._state = {**self._state, "deleting": True}
            result = self._result
            records_by_path = dict(self._records_by_path)
            roots = list(result["roots"])
            scan_id = result["scanId"]

        try:
            groups = {group["id"]: group for group in result["groups"]}
            plans: list[dict[str, Any]] = []
            seen_groups: set[str] = set()
            for decision in decisions:
                if not isinstance(decision, dict):
                    raise ApiError(400, "Each cleanup decision must name a group and a file to keep.")
                group_id = decision.get("groupId")
                keep_path = decision.get("keep")
                if not isinstance(group_id, str) or not isinstance(keep_path, str):
                    raise ApiError(400, "Each cleanup decision must name a group and a file to keep.")
                if group_id in seen_groups:
                    raise ApiError(400, "Each duplicate group can only be cleaned once.")
                seen_groups.add(group_id)
                group = groups.get(group_id)
                if group is None:
                    raise ApiError(409, "A duplicate group is stale. Refresh the scan and try again.")
                group_paths = {record["path"] for record in group["files"]}
                if keep_path not in group_paths:
                    raise ApiError(400, "The file to keep must belong to the duplicate group.")

                keep_record = records_by_path[keep_path]
                targets = [record for record in group["files"] if record["path"] != keep_path]
                self._assert_safe_path(
                    Path(keep_path),
                    keep_record,
                    roots,
                    verify_checksum=True,
                    expected_checksum=group["checksum"],
                )
                for record in targets:
                    self._assert_safe_path(
                        Path(record["path"]),
                        record,
                        roots,
                        verify_checksum=True,
                        expected_checksum=group["checksum"],
                    )
                plans.append({"group": group, "keep": keep_record, "targets": targets})
        except Exception:
            with self._lock:
                self._state = {**self._state, "deleting": False}
            raise

        deleted: list[dict[str, Any]] = []
        deletion_errors: list[dict[str, str]] = []
        freed_bytes = 0
        for plan in plans:
            for record in plan["targets"]:
                path = Path(record["path"])
                try:
                    info = path.lstat()
                    if (
                        info.st_size != record["size"]
                        or info.st_mtime_ns != record["modifiedNs"]
                        or not stat.S_ISREG(info.st_mode)
                        or stat.S_ISLNK(info.st_mode)
                    ):
                        raise OSError("File changed after verification")
                    os.unlink(path)
                except OSError as exc:
                    deletion_errors.append({"path": str(path), "error": str(exc)})
                    continue
                deleted.append({"path": str(path), "size": record["size"]})
                freed_bytes += record["size"]

        deleted_paths = {record["path"] for record in deleted}
        with self._lock:
            if self._scan_id == scan_id:
                self._records = [
                    record for record in self._records if record["path"] not in deleted_paths
                ]
                self._records_by_path = {
                    record["path"]: record for record in self._records
                }
                updated = build_result(
                    scan_id,
                    roots,
                    self._records,
                    result["startedAt"],
                    utc_now(),
                    result.get("errors", []),
                    result.get("includeHidden", False),
                )
                updated["errorCount"] = result.get("errorCount", 0)
                self._result = updated
                self._state = {
                    **self._state,
                    "status": "complete",
                    "deleting": False,
                    "result": updated,
                }
            return {
                "deleted": deleted,
                "freedBytes": freed_bytes,
                "errors": deletion_errors,
                "result": self._result,
            }


STATIC_FILES = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/static/app.js": ("app.js", "text/javascript; charset=utf-8"),
    "/static/styles.css": ("styles.css", "text/css; charset=utf-8"),
    "/static/favicon.svg": ("favicon.svg", "image/svg+xml"),
}


class DuplicateFinderServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address: tuple[str, int], manager: ScanManager):
        self.manager = manager
        self.auth_token = secrets.token_urlsafe(32)
        super().__init__(address, DuplicateFinderHandler)


class DuplicateFinderHandler(BaseHTTPRequestHandler):
    server: DuplicateFinderServer

    def _valid_host(self) -> bool:
        host = self.headers.get("Host", "")
        try:
            parsed = urlsplit(f"//{host}")
            return parsed.hostname in {"127.0.0.1", "localhost"} and parsed.port == self.server.server_port
        except ValueError:
            return False

    def _security_headers(self, allow_frame: bool = False) -> None:
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("X-Frame-Options", "SAMEORIGIN" if allow_frame else "DENY")
        self.send_header("Referrer-Policy", "no-referrer")
        frame_ancestors = "'self'" if allow_frame else "'none'"
        self.send_header(
            "Content-Security-Policy",
            "default-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; "
            "style-src 'self' 'unsafe-inline'; script-src 'self'; connect-src 'self'; "
            f"frame-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors {frame_ancestors}",
        )

    def _send_json(self, status: int, payload: dict[str, Any]) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self._security_headers()
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _send_static(self, path: str) -> None:
        entry = STATIC_FILES.get(path)
        if entry is None:
            raise ApiError(404, "Not found.")
        filename, content_type = entry
        body = (Path(__file__).parent / "static" / filename).read_bytes()
        self.send_response(200)
        self._security_headers()
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        try:
            if not self._valid_host():
                raise ApiError(403, "Invalid host header.")
            parsed = urlsplit(self.path)
            if parsed.path in STATIC_FILES:
                self._send_static(parsed.path)
                return
            if parsed.path == "/api/config":
                home = Path.home()
                suggestions = [
                    str(path)
                    for path in [
                        home / "Desktop",
                        home / "Documents",
                        home / "Downloads",
                        home / "Pictures",
                        home / "Videos",
                    ]
                    if path.is_dir()
                ]
                self._send_json(
                    200,
                    {
                        "home": str(home),
                        "suggestions": suggestions,
                        "csrfToken": self.server.auth_token,
                    },
                )
                return
            if parsed.path == "/api/state":
                self._send_json(200, self.server.manager.state())
                return
            if parsed.path == "/api/preview":
                query = parse_qs(parsed.query)
                token = query.get("token", [""])[0]
                if not secrets.compare_digest(token, self.server.auth_token):
                    raise ApiError(403, "Invalid preview token.")
                path, record = self.server.manager.preview(query.get("path", [""])[0])
                self._send_preview(path, record)
                return
            raise ApiError(404, "Not found.")
        except ApiError as exc:
            self._send_json(exc.status, {"error": exc.message})
        except Exception:
            self._send_json(500, {"error": "The request could not be completed."})

    def do_POST(self) -> None:
        try:
            if not self._valid_host():
                raise ApiError(403, "Invalid host header.")
            token = self.headers.get("X-DupeScope-Token", "")
            if not secrets.compare_digest(token, self.server.auth_token):
                raise ApiError(403, "Invalid request token.")
            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError as exc:
                raise ApiError(400, "Invalid request length.") from exc
            if length <= 0 or length > MAX_REQUEST_BYTES:
                raise ApiError(413, "Request body is missing or too large.")
            try:
                payload = json.loads(self.rfile.read(length).decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise ApiError(400, "Request body must be valid JSON.") from exc
            if not isinstance(payload, dict):
                raise ApiError(400, "Request body must be a JSON object.")

            path = urlsplit(self.path).path
            if path == "/api/scan":
                state = self.server.manager.start(
                    payload.get("roots", []), bool(payload.get("includeHidden", False))
                )
                self._send_json(202, state)
                return
            if path == "/api/scan/cancel":
                self._send_json(200, self.server.manager.cancel())
                return
            if path == "/api/delete":
                self._send_json(200, self.server.manager.delete(payload.get("decisions")))
                return
            raise ApiError(404, "Not found.")
        except ScanValidationError as exc:
            self._send_json(400, {"error": str(exc)})
        except ApiError as exc:
            self._send_json(exc.status, {"error": exc.message})
        except Exception:
            self._send_json(500, {"error": "The request could not be completed."})

    def _send_preview(self, path: Path, record: dict[str, Any]) -> None:
        kind = record["preview"]
        if kind == "none":
            raise ApiError(415, "This file type does not have a preview.")
        size = path.stat().st_size
        if kind == "text":
            with path.open("rb") as handle:
                body = handle.read(MAX_TEXT_PREVIEW_BYTES + 1)
            truncated = len(body) > MAX_TEXT_PREVIEW_BYTES
            body = body[:MAX_TEXT_PREVIEW_BYTES]
            self.send_response(200)
            self._security_headers(allow_frame=True)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "private, no-store")
            if truncated:
                self.send_header("X-Preview-Truncated", "true")
            self.end_headers()
            self.wfile.write(body)
            return

        content_type = mimetypes.guess_type(path.name)[0] or "application/octet-stream"
        range_header = self.headers.get("Range")
        start = 0
        end = max(0, size - 1)
        status = 200
        if range_header and kind in {"video", "audio", "pdf"} and size > 0:
            try:
                units, value = range_header.split("=", 1)
                if units.strip() != "bytes":
                    raise ValueError
                first, last = value.split("-", 1)
                if not first:
                    suffix_length = int(last)
                    start = max(0, size - suffix_length)
                else:
                    start = int(first)
                    if last:
                        end = min(int(last), size - 1)
                if start < 0 or start >= size or end < start:
                    raise ValueError
            except ValueError:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{size}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            status = 206

        length = max(0, end - start + 1) if size else 0
        self.send_response(status)
        self._security_headers(allow_frame=True)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(length))
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "private, no-store")
        self.send_header("Content-Disposition", "inline")
        if status == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        if length == 0:
            return
        with path.open("rb") as handle:
            handle.seek(start)
            remaining = length
            while remaining:
                chunk = handle.read(min(1024 * 1024, remaining))
                if not chunk:
                    break
                self.wfile.write(chunk)
                remaining -= len(chunk)

    def log_request(self, code: int | str = "-", size: int | str = "-") -> None:
        self.log_message("%s %s", self.command, urlsplit(self.path).path)


def run(port: int = 8765, open_browser: bool = False) -> None:
    manager = ScanManager()
    server = DuplicateFinderServer(("127.0.0.1", port), manager)
    url = f"http://127.0.0.1:{server.server_port}"
    print(f"DupeScope is running at {url}")
    print("Press Ctrl+C to stop. Files never leave this computer.")
    if open_browser:
        threading.Timer(0.4, lambda: webbrowser.open(url)).start()
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
