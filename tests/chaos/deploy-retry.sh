#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
: "${KUBECONFIG:?Set the isolated kind cluster kubeconfig}"
kubectl_bin="${KUBECTL:-kubectl}"
context="$("$kubectl_bin" --kubeconfig "$KUBECONFIG" config current-context)"
k=("$kubectl_bin" --kubeconfig "$KUBECONFIG" --context "$context")
ns=mini-ai-retry
image=python:3.13-alpine
docker image inspect "$image" >/dev/null 2>&1 || docker pull --platform linux/amd64 "$image"
archive="$(mktemp)"
trap 'unlink "$archive"' EXIT
docker save --platform linux/amd64 -o "$archive" "$image"
node_a="$("${k[@]}" get node -l chaos-gpu-node=node-a -o jsonpath='{.items[0].metadata.name}')"
node_b="$("${k[@]}" get node -l chaos-gpu-node=node-b -o jsonpath='{.items[0].metadata.name}')"
for node in "$node_a" "$node_b"; do
  test -n "$node"
  docker exec --privileged -i "$node" ctr --namespace=k8s.io images import --platform linux/amd64 - < "$archive"
done
"${k[@]}" create namespace "$ns"
"${k[@]}" label namespace "$ns" chaos-retry-fixture=true
python3 - <<'PY' | "${k[@]}" create -f -
import json
import secrets
password = secrets.token_hex(24)
print(json.dumps({
    "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "postgres-test", "namespace": "mini-ai-retry"},
    "stringData": {"password": password, "database-url": f"postgresql://postgres:{password}@postgres:5432/postgres"},
}))
PY
sed 's/namespace: mini-ai-chaos/namespace: mini-ai-retry/g; s/name: mini-ai-chaos$/name: mini-ai-retry/' lab.yaml | "${k[@]}" apply -f -
"${k[@]}" -n "$ns" run retry-client --image="$image" --image-pull-policy=Never --restart=Never --command --     python3 -c 'import time; time.sleep(86400)'
"${k[@]}" -n "$ns" rollout status deploy/postgres --timeout=120s
"${k[@]}" -n "$ns" rollout status deploy/api --timeout=120s
"${k[@]}" -n "$ns" wait --for=condition=Ready pod/retry-client --timeout=90s
