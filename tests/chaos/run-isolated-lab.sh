#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"
kubectl_bin="${KUBECTL:-kubectl}"
helm_bin="${HELM:-helm}"
: "${CI_KIND_NODE_IMAGE:=kindest/node:v1.37.0}"
lab="$(mktemp -d)"
cluster="mini-ai-m19-chaos-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
kubeconfig="$lab/kubeconfig"
started=false

cleanup() {
  local result=$?
  trap - EXIT
  if (( result != 0 )) && [[ -s "$kubeconfig" ]]; then
    "$kubectl_bin" --kubeconfig "$kubeconfig" get nodes,pods -A -o wide || true
    "$kubectl_bin" --kubeconfig "$kubeconfig" -n mini-ai-chaos logs deployment/api --all-pods --tail=80 || true
    "$kubectl_bin" --kubeconfig "$kubeconfig" -n mini-ai-retry logs deployment/api --all-pods --tail=80 || true
  fi
  if "$started"; then kind delete cluster --name "$cluster" --kubeconfig "$kubeconfig" || true; fi
  rm -rf -- "$lab"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

started=true
kind create cluster --name "$cluster" --config tests/chaos/kind.yaml \
  --kubeconfig "$kubeconfig" --image "$CI_KIND_NODE_IMAGE" --wait 120s
export KUBECONFIG="$kubeconfig" KUBECTL="$kubectl_bin" KUBE_CONTEXT="kind-$cluster" HELM="$helm_bin"
"$kubectl_bin" --kubeconfig "$KUBECONFIG" wait --for=condition=Ready node --all --timeout=120s

tests/chaos/build-image.sh
tests/chaos/deploy-lab.sh
tests/chaos/install-chaos.sh
python3 tests/chaos/acceptance.py --kubectl "$kubectl_bin" --context "$KUBE_CONTEXT"
tests/chaos/deploy-retry.sh
if [[ -n "${CHAOS_RETRY_RESULTS:-}" ]]; then
  : > "$CHAOS_RETRY_RESULTS"
  python3 tests/chaos/retry_acceptance.py | tee -a "$CHAOS_RETRY_RESULTS"
  python3 tests/chaos/retry_acceptance.py --concurrent-only | tee -a "$CHAOS_RETRY_RESULTS"
else
  python3 tests/chaos/retry_acceptance.py
  python3 tests/chaos/retry_acceptance.py --concurrent-only
fi

echo "Isolated Chaos Mesh acceptance passed: Pod kill, PostgreSQL partition/recovery, six response-loss cases, and two-Pod concurrent idempotency."
