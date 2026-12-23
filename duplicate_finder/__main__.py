import argparse
import sys

from .app import run
from .service import SERVICE_NAME, ServiceError, SystemdUserService


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Find and safely remove duplicate files.")
    parser.add_argument("--port", type=int, default=8765, help="Loopback port (default: 8765)")
    parser.add_argument("--open", action="store_true", help="Open the dashboard in a browser")
    parser.add_argument(
        "--service",
        choices=("install", "remove", "status"),
        metavar="ACTION",
        help="Manage the systemd user service: install/start, remove, or show status",
    )
    args = parser.parse_args(argv)
    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    if args.service and args.open:
        parser.error("--open can only be used in foreground mode")

    if args.service:
        try:
            service = SystemdUserService()
            if args.service == "install":
                url = service.install(args.port)
                print(f"DupeScope service installed and started at {url}")
                print("It will also start at login. View logs with:")
                print(f"journalctl --user -u {SERVICE_NAME}")
                return 0
            if args.service == "remove":
                service.remove()
                print("DupeScope service disabled and removed.")
                return 0
            result = service.status()
            if result.stdout:
                print(result.stdout, end="")
            if result.stderr:
                print(result.stderr, end="", file=sys.stderr)
            return result.returncode
        except ServiceError as exc:
            print(f"Service error: {exc}", file=sys.stderr)
            return 1

    run(args.port, args.open)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
