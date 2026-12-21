#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${RELEASE_TAG:?Set the version tag}"
if [[ ! "$RELEASE_TAG" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
  printf 'Expected a release tag such as v0.1.0\n' >&2
  exit 1
fi

case "${1:-}" in
  check)
    : "${DEFAULT_BRANCH:?Set the repository default branch}"
    git check-ref-format "refs/heads/$DEFAULT_BRANCH"
    git merge-base --is-ancestor HEAD "refs/remotes/origin/$DEFAULT_BRANCH" || {
      printf 'Release commit must be on the default branch\n' >&2
      exit 1
    }
    python3 - "$RELEASE_TAG" <<'PY'
import json
import sys
import tomllib
from pathlib import Path

version = sys.argv[1][1:]
with Path("crates/server/Cargo.toml").open("rb") as source:
    api = tomllib.load(source)["package"]["version"]
if isinstance(api, dict) and api.get("workspace"):
    with Path("Cargo.toml").open("rb") as source:
        api = tomllib.load(source)["workspace"]["package"]["version"]
with Path("web/package.json").open() as source:
    web = json.load(source)["version"]
if (api, web) != (version, version):
    sys.exit(f"Release tag version {version} must match the API package version ({api}) and web/package.json ({web})")
PY
    ;;
  package)
    : "${RELEASE_DIR:?Set the release output directory}"
    binary="${CARGO_TARGET_DIR:-target}/release/mini_ai_platform"
    cli_binary="${CARGO_TARGET_DIR:-target}/release/mini-ai"
    test -x "$binary"
    test -x "$cli_binary"
    test -s web/dist/index.html
    mkdir -p "$RELEASE_DIR"
    prefix="mini-ai-platform-$RELEASE_TAG"
    archive_root="$(mktemp -d)"
    trap 'rm -rf -- "$archive_root"' EXIT
    install -m 755 "$binary" "$archive_root/mini_ai_platform"
    install -m 755 "$cli_binary" "$archive_root/mini-ai"
    install -m 644 .env.example README.md "$archive_root/"
    tar -C "$archive_root" -czf "$RELEASE_DIR/$prefix-linux-x86_64.tar.gz" mini_ai_platform .env.example README.md
    tar -C "$archive_root" -czf "$RELEASE_DIR/$prefix-cli-linux-x86_64.tar.gz" mini-ai
    tar -C web/dist -czf "$RELEASE_DIR/$prefix-web.tar.gz" .
    (
      cd "$RELEASE_DIR"
      sha256sum "$prefix-linux-x86_64.tar.gz" "$prefix-cli-linux-x86_64.tar.gz" "$prefix-web.tar.gz" > SHA256SUMS
    )
    ;;
  *)
    printf 'Usage: %s check|package\n' "$0" >&2
    exit 2
    ;;
esac
