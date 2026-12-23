#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
: "${KUBECONFIG:?Set an explicit kubeconfig for the isolated kind cluster}"
kubectl_bin="${KUBECTL:-kubectl}"
context="$("$kubectl_bin" --kubeconfig "$KUBECONFIG" config current-context)"
k=("$kubectl_bin" --kubeconfig "$KUBECONFIG" --context "$context")
namespace=mini-ai-chaos
archive="$(mktemp)"
trap 'unlink "$archive"' EXIT
if ! docker image inspect postgres:17-alpine >/dev/null 2>&1; then
  docker pull --platform linux/amd64 postgres:17-alpine
fi
docker save --platform linux/amd64 -o "$archive" mini-ai-platform-chaos:local postgres:17-alpine
for node in "$("${k[@]}" get node -l chaos-gpu-node=node-a -o jsonpath='{.items[0].metadata.name}')" \
            "$("${k[@]}" get node -l chaos-gpu-node=node-b -o jsonpath='{.items[0].metadata.name}')"; do
  docker exec --privileged -i "$node" ctr --namespace=k8s.io images import --platform linux/amd64 - < "$archive"
done
"${k[@]}" wait --for=condition=Ready node --all --timeout=120s
for node_capacity in node-a:4 node-b:2; do
  label="${node_capacity%:*}"
  cards="${node_capacity#*:}"
  target_node="$("${k[@]}" get node -l "chaos-gpu-node=$label" -o jsonpath='{.items[0].metadata.name}')"
  test -n "$target_node"
  "${k[@]}" patch node "$target_node" --subresource=status --type=json \
    -p "[{\"op\":\"add\",\"path\":\"/status/capacity/example.com~1mock-gpu\",\"value\":\"$cards\"}]"
done
"${k[@]}" create namespace "$namespace" --dry-run=client -o yaml | "${k[@]}" apply -f -
python3 - <<'PY' | "${k[@]}" create -f -
import json
import secrets
password = secrets.token_hex(24)
print(json.dumps({
    "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "postgres-test", "namespace": "mini-ai-chaos"},
    "stringData": {"password": password, "database-url": f"postgresql://postgres:{password}@postgres:5432/postgres"},
}))
PY
"${k[@]}" apply -f lab.yaml
"${k[@]}" -n "$namespace" rollout status deployment/postgres --timeout=150s
"${k[@]}" -n "$namespace" rollout status deployment/api --timeout=150s
