#!/usr/bin/env bash
# Package the current Linux x86_64 binary and its matching local glibc runtime.
set -euo pipefail
cd "$(dirname "$0")/../.."
cargo build --locked --package mini_ai_platform --bin mini_ai_platform
binary="${CARGO_TARGET_DIR:-target}/debug/mini_ai_platform"
staging="$(mktemp -d)"
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$staging"' EXIT
install -Dm755 "$binary" "$staging/app"
loader="$(ldd "$binary" | awk '/ld-linux/ {print $1; exit}')"
test -n "$loader"
install -Dm755 "$loader" "$staging$loader"
while IFS= read -r library; do
  install -Dm755 "$library" "$staging/lib/${library##*/}"
done < <(ldd "$binary" | awk '/=> \// {print $3}')
printf 'FROM scratch\nCOPY . /\nENV LD_LIBRARY_PATH=/lib\nUSER 65532:65532\nENTRYPOINT ["/app"]\n' |
  docker build -t mini-ai-platform-chaos:local -f - "$staging"
