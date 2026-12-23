from __future__ import annotations

import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Callable, Sequence


SERVICE_NAME = "dupescope.service"
Runner = Callable[..., subprocess.CompletedProcess[str]]


class ServiceError(RuntimeError):
    pass


def default_unit_path() -> Path:
    config_home = Path(
        os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
    ).expanduser()
    return config_home / "systemd" / "user" / SERVICE_NAME


def quote_unit_value(value: str) -> str:
    if "\n" in value or "\r" in value:
        raise ServiceError("Service paths cannot contain newlines.")
    escaped = value.replace("%", "%%").replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def build_unit(project_root: Path, python_executable: Path, port: int) -> str:
    return f"""[Unit]
Description=DupeScope local duplicate file dashboard
After=network.target

[Service]
Type=simple
WorkingDirectory={quote_unit_value(str(project_root))}
Environment=PYTHONUNBUFFERED=1
ExecStart={quote_unit_value(str(python_executable))} -m duplicate_finder --port {port}
Restart=on-failure
RestartSec=3
NoNewPrivileges=true
RestrictSUIDSGID=true

[Install]
WantedBy=default.target
"""


class SystemdUserService:
    def __init__(
        self,
        unit_path: Path | None = None,
        runner: Runner | None = None,
        systemctl: str | None = None,
    ) -> None:
        self.unit_path = unit_path or default_unit_path()
        self._runner = runner or subprocess.run
        self._systemctl = systemctl if systemctl is not None else shutil.which("systemctl")

    def _execute(self, arguments: Sequence[str]) -> subprocess.CompletedProcess[str]:
        if not self._systemctl:
            raise ServiceError(
                "systemctl was not found. Service mode requires Linux with systemd user services."
            )
        command = [self._systemctl, "--user", *arguments]
        try:
            return self._runner(
                command,
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError as exc:
            raise ServiceError(f"Could not run systemctl: {exc}") from exc

    def _checked(self, arguments: Sequence[str]) -> subprocess.CompletedProcess[str]:
        result = self._execute(arguments)
        if result.returncode != 0:
            detail = (result.stderr or result.stdout).strip()
            suffix = f": {detail}" if detail else ""
            raise ServiceError(
                f"systemctl {' '.join(arguments)} failed with exit code {result.returncode}{suffix}"
            )
        return result

    def install(
        self,
        port: int,
        project_root: Path | None = None,
        python_executable: Path | None = None,
    ) -> str:
        if not 1 <= port <= 65535:
            raise ServiceError("The service port must be between 1 and 65535.")
        if not self._systemctl:
            raise ServiceError(
                "systemctl was not found. Service mode requires Linux with systemd user services."
            )
        if self.unit_path.exists():
            raise ServiceError(
                f"{self.unit_path} already exists. Remove the service before reinstalling it."
            )

        root = (project_root or Path(__file__).resolve().parent.parent).resolve()
        python = (python_executable or Path(sys.executable)).resolve()
        if not (root / "duplicate_finder" / "__main__.py").is_file():
            raise ServiceError(f"DupeScope was not found under {root}.")
        if not python.is_file():
            raise ServiceError(f"Python executable was not found at {python}.")

        self.unit_path.parent.mkdir(parents=True, exist_ok=True)
        try:
            with self.unit_path.open("x", encoding="utf-8") as handle:
                handle.write(build_unit(root, python, port))
        except FileExistsError as exc:
            raise ServiceError(f"{self.unit_path} already exists.") from exc

        try:
            self._checked(["daemon-reload"])
            self._checked(["enable", "--now", SERVICE_NAME])
        except ServiceError as exc:
            raise ServiceError(f"{exc}. The unit file remains at {self.unit_path}.") from exc
        return f"http://127.0.0.1:{port}"

    def remove(self) -> None:
        if not self.unit_path.exists():
            raise ServiceError("The DupeScope user service is not installed.")
        self._checked(["disable", "--now", SERVICE_NAME])
        self.unit_path.unlink()
        self._checked(["daemon-reload"])

    def status(self) -> subprocess.CompletedProcess[str]:
        return self._execute(["status", SERVICE_NAME, "--no-pager", "--full"])
