import argparse

from .app import run


def main() -> None:
    parser = argparse.ArgumentParser(description="Find and safely remove duplicate files.")
    parser.add_argument("--port", type=int, default=8765, help="Loopback port (default: 8765)")
    parser.add_argument("--open", action="store_true", help="Open the dashboard in a browser")
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("--port must be between 1 and 65535")
    run(args.port, args.open)


if __name__ == "__main__":
    main()
