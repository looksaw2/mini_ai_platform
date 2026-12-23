#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf -- "$tmp"' EXIT
mkdir -p "$tmp/bin"
touch "$tmp/kubeconfig"

cat > "$tmp/bin/docker" <<'DOCKER'
#!/usr/bin/env bash
set -euo pipefail
state="${FAKE_DOCKER_STATE:?}"
case "$1" in
  image)
    [[ "${2:-}" == inspect && "${3:-}" == postgres:17-alpine ]] || exit 2
    [[ -f "$state/postgres-present" ]]
    ;;
  pull)
    [[ "${2:-}" == --platform && "${3:-}" == linux/amd64 && "${4:-}" == postgres:17-alpine ]] || exit 2
    touch "$state/postgres-present"
    ;;
  save)
    [[ -f "$state/postgres-present" ]] || { echo "postgres image was not pulled before docker save" >&2; exit 1; }
    ;;
  exec) ;;
  *) echo "unexpected docker command: $*" >&2; exit 2 ;;
esac
DOCKER

cat > "$tmp/bin/kubectl" <<'KUBECTL'
#!/usr/bin/env bash
set -euo pipefail
case " $* " in
  *" config current-context "*) echo kind-preflight-test ;;
  *" create -f - "*) cat >/dev/null ;;
  *" get node "*)
    if [[ "$*" == *chaos-gpu-node=node-a* ]]; then echo control-plane; else echo worker; fi
    ;;
  *) ;;
esac
KUBECTL
chmod +x "$tmp/bin/docker" "$tmp/bin/kubectl"

FAKE_DOCKER_STATE="$tmp" KUBECONFIG="$tmp/kubeconfig" KUBECTL="$tmp/bin/kubectl" \
  PATH="$tmp/bin:$PATH" bash "$repo_root/tests/chaos/deploy-lab.sh"

test -f "$tmp/postgres-present"
echo "deploy-lab pulls the missing PostgreSQL image before saving the kind image archive"
