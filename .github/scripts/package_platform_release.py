#!/usr/bin/env python3
"""Package the API and CLI binaries for one native release platform."""

import argparse
import re
import tarfile
import zipfile
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
PLATFORMS = (
    "linux-x86_64",
    "windows-x86_64",
    "macos-x86_64",
    "macos-aarch64",
)


def add_archive(archive_path: Path, files: list[tuple[Path, str]], windows: bool) -> None:
    if windows:
        with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for source, name in files:
                archive.write(source, arcname=name)
    else:
        with tarfile.open(archive_path, "w:gz") as archive:
            for source, name in files:
                archive.add(source, arcname=name, recursive=False)


def package_platform(tag: str, platform: str, binary_dir: Path, output_dir: Path) -> list[Path]:
    if not re.fullmatch(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", tag):
        raise ValueError(f"invalid release tag: {tag}")
    if platform not in PLATFORMS:
        raise ValueError(f"unsupported release platform: {platform}")

    windows = platform.startswith("windows-")
    suffix = ".exe" if windows else ""
    binary_names = [f"mini_ai_platform{suffix}", f"mini-ai{suffix}"]
    api_files = [(binary_dir / binary_names[0], binary_names[0]), (ROOT / ".env.example", ".env.example"),
                 (ROOT / "README.md", "README.md")]
    cli_files = [(binary_dir / binary_names[1], binary_names[1])]
    missing = [source.name for source, _ in api_files + cli_files if not source.is_file()]
    if missing:
        raise FileNotFoundError(f"missing release input(s): {', '.join(missing)}")

    output_dir.mkdir(parents=True, exist_ok=True)
    extension = ".zip" if windows else ".tar.gz"
    api_archive = output_dir / f"mini-ai-platform-{tag}-{platform}{extension}"
    cli_archive = output_dir / f"mini-ai-platform-{tag}-cli-{platform}{extension}"
    add_archive(api_archive, api_files, windows)
    add_archive(cli_archive, cli_files, windows)
    return [api_archive, cli_archive]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--platform", required=True, choices=PLATFORMS)
    parser.add_argument("--binary-dir", required=True, type=Path)
    parser.add_argument("--output-dir", required=True, type=Path)
    args = parser.parse_args()
    try:
        for archive in package_platform(args.tag, args.platform, args.binary_dir, args.output_dir):
            print(archive)
    except (FileNotFoundError, ValueError) as error:
        parser.error(str(error))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
