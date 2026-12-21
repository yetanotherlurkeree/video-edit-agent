from __future__ import annotations

import hashlib
import mimetypes
import os
import stat
import threading
from collections import defaultdict
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable


ProgressCallback = Callable[[dict[str, Any]], None]

CATEGORY_COLORS = {
    "Images": "#6c5ce7",
    "Videos": "#e17055",
    "Audio": "#00a8a8",
    "Documents": "#2d8cff",
    "Archives": "#e0a100",
    "Other": "#8395a7",
}

TEXT_EXTENSIONS = {
    ".csv",
    ".json",
    ".log",
    ".md",
    ".py",
    ".sh",
    ".toml",
    ".txt",
    ".xml",
    ".yaml",
    ".yml",
}


class ScanCancelled(Exception):
    pass


class ScanValidationError(ValueError):
    pass


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def file_category(path: Path) -> str:
    mime_type, _ = mimetypes.guess_type(path.name)
    if mime_type:
        major = mime_type.split("/", 1)[0]
        if major == "image":
            return "Images"
        if major == "video":
            return "Videos"
        if major == "audio":
            return "Audio"
        if mime_type == "application/pdf" or major == "text":
            return "Documents"
        if mime_type in {
            "application/zip",
            "application/x-tar",
            "application/gzip",
            "application/x-7z-compressed",
            "application/x-rar-compressed",
        }:
            return "Archives"

    extension = path.suffix.lower()
    if extension in {".doc", ".docx", ".odt", ".rtf", ".xls", ".xlsx", ".ppt", ".pptx"}:
        return "Documents"
    if extension in {".7z", ".bz2", ".gz", ".rar", ".tar", ".xz", ".zip"}:
        return "Archives"
    if extension in TEXT_EXTENSIONS:
        return "Documents"
    return "Other"


def preview_kind(path: Path) -> str:
    category = file_category(path)
    extension = path.suffix.lower()
    if category == "Images" and extension != ".svg":
        return "image"
    if category == "Videos":
        return "video"
    if category == "Audio":
        return "audio"
    if extension == ".pdf":
        return "pdf"
    if extension in TEXT_EXTENSIONS:
        return "text"
    return "none"


def normalize_roots(values: list[str]) -> list[str]:
    if not values:
        raise ScanValidationError("Choose at least one folder to scan.")

    roots: list[Path] = []
    for value in values:
        if not isinstance(value, str) or not value.strip():
            raise ScanValidationError("Every scan folder must be a non-empty path.")
        try:
            root = Path(value).expanduser().resolve(strict=True)
        except (OSError, RuntimeError) as exc:
            raise ScanValidationError(f"Folder is not accessible: {value}") from exc
        if not root.is_dir():
            raise ScanValidationError(f"Not a folder: {value}")
        for existing in roots:
            if root == existing or root in existing.parents or existing in root.parents:
                raise ScanValidationError("Scan folders must not overlap. Remove the nested folder.")
        roots.append(root)

    return [str(root) for root in roots]


def checksum_file(path: str, cancel_event: threading.Event | None = None) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            if cancel_event is not None and cancel_event.is_set():
                raise ScanCancelled()
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def _record_for_path(path: Path, include_hidden: bool) -> dict[str, Any] | None:
    if not include_hidden and path.name.startswith("."):
        return None
    try:
        info = path.lstat()
    except OSError:
        return None
    if not stat.S_ISREG(info.st_mode) or stat.S_ISLNK(info.st_mode):
        return None
    return {
        "path": str(path),
        "name": path.name,
        "extension": path.suffix.lower().lstrip(".") or "file",
        "category": file_category(path),
        "size": info.st_size,
        "modified": info.st_mtime,
        "modifiedNs": info.st_mtime_ns,
        "checksum": None,
        "preview": preview_kind(path),
    }


def _hash_record(
    record: dict[str, Any], cancel_event: threading.Event | None
) -> tuple[str | None, str | None]:
    path = Path(record["path"])
    try:
        before = path.lstat()
        if not stat.S_ISREG(before.st_mode) or stat.S_ISLNK(before.st_mode):
            return None, "File is no longer a regular file."
        if before.st_size != record["size"] or before.st_mtime_ns != record["modifiedNs"]:
            return None, "File changed before it could be hashed."
        checksum = checksum_file(str(path), cancel_event)
        after = path.lstat()
        if after.st_size != before.st_size or after.st_mtime_ns != before.st_mtime_ns:
            return None, "File changed while it was being hashed."
        return checksum, None
    except ScanCancelled:
        raise
    except OSError as exc:
        return None, str(exc)


def build_groups(records: list[dict[str, Any]]) -> list[dict[str, Any]]:
    checksum_groups: dict[tuple[int, str, str], list[dict[str, Any]]] = defaultdict(list)
    for record in records:
        checksum = record.get("checksum")
        if checksum:
            key = (record["size"], record["category"], checksum)
            checksum_groups[key].append(record)

    groups: list[dict[str, Any]] = []
    for (size, category, checksum), files in checksum_groups.items():
        if len(files) < 2:
            continue
        ordered_files = sorted((dict(record) for record in files), key=lambda item: item["path"])
        group_id = hashlib.sha256(
            f"{category}:{size}:{checksum}".encode("utf-8")
        ).hexdigest()[:20]
        groups.append(
            {
                "id": group_id,
                "category": category,
                "size": size,
                "checksum": checksum,
                "copyCount": len(ordered_files),
                "duplicateBytes": size * len(ordered_files),
                "reclaimableBytes": size * (len(ordered_files) - 1),
                "files": ordered_files,
            }
        )

    return sorted(
        groups,
        key=lambda group: (-group["reclaimableBytes"], group["files"][0]["name"].lower()),
    )


def build_result(
    scan_id: str,
    roots: list[str],
    records: list[dict[str, Any]],
    started_at: str,
    completed_at: str,
    errors: list[dict[str, str]],
    include_hidden: bool,
) -> dict[str, Any]:
    groups = build_groups(records)
    type_stats: dict[str, dict[str, Any]] = {}
    location_stats: dict[str, dict[str, Any]] = {}

    for record in records:
        category = record["category"]
        type_bucket = type_stats.setdefault(
            category,
            {
                "category": category,
                "color": CATEGORY_COLORS.get(category, CATEGORY_COLORS["Other"]),
                "fileCount": 0,
                "totalBytes": 0,
                "duplicateFiles": 0,
                "duplicateBytes": 0,
                "reclaimableBytes": 0,
            },
        )
        type_bucket["fileCount"] += 1
        type_bucket["totalBytes"] += record["size"]

        parent = str(Path(record["path"]).parent)
        location_bucket = location_stats.setdefault(
            parent,
            {
                "path": parent,
                "fileCount": 0,
                "totalBytes": 0,
                "duplicateFiles": 0,
                "duplicateBytes": 0,
                "reclaimableBytes": 0,
            },
        )
        location_bucket["fileCount"] += 1
        location_bucket["totalBytes"] += record["size"]

    for group in groups:
        type_bucket = type_stats[group["category"]]
        type_bucket["duplicateFiles"] += group["copyCount"]
        type_bucket["duplicateBytes"] += group["duplicateBytes"]
        type_bucket["reclaimableBytes"] += group["reclaimableBytes"]

        for index, record in enumerate(group["files"]):
            location_bucket = location_stats[str(Path(record["path"]).parent)]
            location_bucket["duplicateFiles"] += 1
            location_bucket["duplicateBytes"] += record["size"]
            if index > 0:
                location_bucket["reclaimableBytes"] += record["size"]

    locations = sorted(
        location_stats.values(), key=lambda item: (-item["totalBytes"], item["path"])
    )[:25]
    by_type = sorted(
        type_stats.values(), key=lambda item: (-item["totalBytes"], item["category"])
    )

    return {
        "version": 1,
        "scanId": scan_id,
        "roots": roots,
        "includeHidden": include_hidden,
        "startedAt": started_at,
        "completedAt": completed_at,
        "totalFiles": len(records),
        "totalBytes": sum(record["size"] for record in records),
        "duplicateGroups": len(groups),
        "duplicateFiles": sum(group["copyCount"] for group in groups),
        "redundantFiles": sum(group["copyCount"] - 1 for group in groups),
        "duplicateBytes": sum(group["duplicateBytes"] for group in groups),
        "reclaimableBytes": sum(group["reclaimableBytes"] for group in groups),
        "byType": by_type,
        "locations": locations,
        "groups": groups,
        "errorCount": len(errors),
        "errors": errors[:50],
    }


def scan_duplicates(
    root_values: list[str],
    scan_id: str,
    include_hidden: bool = False,
    progress: ProgressCallback | None = None,
    cancel_event: threading.Event | None = None,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    roots = normalize_roots(root_values)
    started_at = utc_now()
    records: list[dict[str, Any]] = []
    errors: list[dict[str, str]] = []

    def notify(payload: dict[str, Any]) -> None:
        if progress is not None:
            progress(payload)

    notify(
        {
            "phase": "discovering",
            "status": "discovering",
            "percent": 5,
            "indeterminate": True,
            "scanned": 0,
            "message": "Discovering files…",
        }
    )

    for root_value in roots:
        root = Path(root_value)
        for directory, dirnames, filenames in os.walk(root, followlinks=False):
            if cancel_event is not None and cancel_event.is_set():
                raise ScanCancelled()
            directory_path = Path(directory)
            dirnames[:] = sorted(
                name
                for name in dirnames
                if (include_hidden or not name.startswith("."))
                and not (directory_path / name).is_symlink()
            )
            for name in sorted(filenames):
                path = directory_path / name
                record = _record_for_path(path, include_hidden)
                if record is None:
                    continue
                records.append(record)
                if len(records) % 250 == 0:
                    notify(
                        {
                            "phase": "discovering",
                            "status": "discovering",
                            "percent": 5,
                            "indeterminate": True,
                            "scanned": len(records),
                            "currentPath": str(path),
                            "message": f"Discovered {len(records):,} files…",
                        }
                    )

    size_groups: dict[tuple[int, str], list[dict[str, Any]]] = defaultdict(list)
    for record in records:
        size_groups[(record["size"], record["category"])].append(record)
    candidates = [
        record
        for group in size_groups.values()
        if len(group) > 1
        for record in group
    ]

    total_candidates = len(candidates)
    notify(
        {
            "phase": "hashing",
            "status": "hashing",
            "percent": 20 if total_candidates else 100,
            "indeterminate": False,
            "processed": 0,
            "total": total_candidates,
            "scanned": len(records),
            "message": (
                f"Checking {total_candidates:,} possible duplicates…"
                if total_candidates
                else "No possible duplicates found."
            ),
        }
    )

    for index, record in enumerate(candidates, start=1):
        if cancel_event is not None and cancel_event.is_set():
            raise ScanCancelled()
        checksum, error = _hash_record(record, cancel_event)
        if checksum is not None:
            record["checksum"] = checksum
        elif error:
            errors.append({"path": record["path"], "error": error})
        notify(
            {
                "phase": "hashing",
                "status": "hashing",
                "percent": 20 + round(80 * index / total_candidates, 2),
                "indeterminate": False,
                "processed": index,
                "total": total_candidates,
                "scanned": len(records),
                "currentPath": record["path"],
                "message": f"Verified {index:,} of {total_candidates:,} possible duplicates…",
            }
        )

    completed_at = utc_now()
    result = build_result(
        scan_id,
        roots,
        records,
        started_at,
        completed_at,
        errors,
        include_hidden,
    )
    notify(
        {
            "phase": "complete",
            "status": "complete",
            "percent": 100,
            "indeterminate": False,
            "processed": total_candidates,
            "total": total_candidates,
            "scanned": len(records),
            "message": "Scan complete.",
        }
    )
    return result, records
