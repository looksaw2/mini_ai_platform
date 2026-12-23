#!/usr/bin/env bash
set -euo pipefail

: "${CI_KIND_NODE_IMAGE:?Set the kind node image}"
: "${CI_JOB_IMAGE:?Set a small workload image}"

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"
lab="$(mktemp -d)"
cluster="mini-ai-node-failure-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
kubeconfig="$lab/kubeconfig"
kubectl_bin="${KUBECTL:-kubectl}"
victim_stopped=false
started=false
k=("$kubectl_bin" --kubeconfig "$kubeconfig")

cleanup() {
  local result=$?
  trap - EXIT
  if (( result != 0 )) && [[ -s "$kubeconfig" ]]; then
    "${k[@]}" get nodes -o wide || true
    "${k[@]}" -n mini-ai-node-failure get jobs,pods -o wide || true
    "${k[@]}" -n mini-ai-node-failure describe job/failure-recovery || true
  fi
  if "$victim_stopped"; then docker start "${cluster}-worker" >/dev/null || true; fi
  if "$started"; then kind delete cluster --name "$cluster" --kubeconfig "$kubeconfig" || true; fi
  rm -rf -- "$lab"
  exit "$result"
}
trap cleanup EXIT

started=true
kind create cluster --name "$cluster" --config tests/chaos/kind.yaml --kubeconfig "$kubeconfig" \
  --image "$CI_KIND_NODE_IMAGE" --wait 120s
docker image inspect "$CI_JOB_IMAGE" >/dev/null 2>&1 || docker pull --platform=linux/amd64 "$CI_JOB_IMAGE"
docker save --platform=linux/amd64 "$CI_JOB_IMAGE" -o "$lab/job-image.tar"
for node in "${cluster}-control-plane" "${cluster}-worker" "${cluster}-worker2"; do
  docker exec -i "$node" ctr -n k8s.io images import --platform linux/amd64 - < "$lab/job-image.tar"
done

"${k[@]}" wait --for=condition=Ready node --all --timeout=120s
victim="$("${k[@]}" get nodes -l chaos-gpu-node=node-a -o jsonpath='{.items[0].metadata.name}')"
survivor="$("${k[@]}" get nodes -l chaos-gpu-node=node-b -o jsonpath='{.items[0].metadata.name}')"
test -n "$victim" && test -n "$survivor" && test "$victim" != "$survivor"
"${k[@]}" patch node "$victim" --subresource=status --type=merge \
  -p '{"status":{"capacity":{"example.test/mock-gpu":"4"},"allocatable":{"example.test/mock-gpu":"4"}}}' >/dev/null
"${k[@]}" patch node "$survivor" --subresource=status --type=merge \
  -p '{"status":{"capacity":{"example.test/mock-gpu":"2"},"allocatable":{"example.test/mock-gpu":"2"}}}' >/dev/null
"${k[@]}" create namespace mini-ai-node-failure
"${k[@]}" -n mini-ai-node-failure apply -f - <<YAML
apiVersion: batch/v1
kind: Job
metadata:
  name: failure-recovery
spec:
  backoffLimit: 3
  template:
    metadata:
      labels:
        app: failure-recovery
    spec:
      restartPolicy: Never
      tolerations:
        - key: node.kubernetes.io/not-ready
          operator: Exists
          effect: NoExecute
          tolerationSeconds: 5
        - key: node.kubernetes.io/unreachable
          operator: Exists
          effect: NoExecute
          tolerationSeconds: 5
      affinity:
        nodeAffinity:
          preferredDuringSchedulingIgnoredDuringExecution:
            - weight: 100
              preference:
                matchExpressions:
                  - key: chaos-gpu-node
                    operator: In
                    values: [node-a]
      containers:
        - name: worker
          image: $CI_JOB_IMAGE
          command: ["/bin/sh", "-c", "sleep 3600"]
          resources:
            requests: {example.test/mock-gpu: 1}
            limits: {example.test/mock-gpu: 1}
YAML

initial_pod=""
initial_node=""
phase=""
for _ in $(seq 1 90); do
  initial_pod="$("${k[@]}" -n mini-ai-node-failure get pods -l job-name=failure-recovery \
    -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)"
  initial_node="$("${k[@]}" -n mini-ai-node-failure get pod "$initial_pod" \
    -o jsonpath='{.spec.nodeName}' 2>/dev/null || true)"
  phase="$("${k[@]}" -n mini-ai-node-failure get pod "$initial_pod" \
    -o jsonpath='{.status.phase}' 2>/dev/null || true)"
  if [[ "$initial_node" == "$victim" && "$phase" == "Running" ]]; then break; fi
  sleep 2
done
test -n "$initial_pod"
initial_uid="$("${k[@]}" -n mini-ai-node-failure get pod "$initial_pod" -o jsonpath='{.metadata.uid}')"
job_uid="$("${k[@]}" -n mini-ai-node-failure get job failure-recovery -o jsonpath='{.metadata.uid}')"
test -n "$initial_uid" && test -n "$job_uid" && test "$initial_node" = "$victim"
echo "Initial pod $initial_pod/$initial_uid scheduled on $victim; worker shutdown begins."

docker stop "${cluster}-worker" >/dev/null
victim_stopped=true
ready="True"
for _ in $(seq 1 90); do
  ready="$("${k[@]}" get node "$victim" -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true)"
  if [[ "$ready" != "True" && -n "$ready" ]]; then break; fi
  sleep 2
done
test "$ready" != "True"
echo "$victim Ready condition is $ready."

replacement=""
deletion_timestamp=""
for _ in $(seq 1 120); do
  deletion_timestamp="$("${k[@]}" -n mini-ai-node-failure get pod "$initial_pod" \
    -o jsonpath='{.metadata.deletionTimestamp}' 2>/dev/null || true)"
  if [[ -n "$deletion_timestamp" ]]; then
    replacement="$("${k[@]}" -n mini-ai-node-failure get pods -l job-name=failure-recovery \
      -o jsonpath='{range .items[*]}{.metadata.name}{"\t"}{.spec.nodeName}{"\t"}{.status.phase}{"\n"}{end}' \
      | awk -F '\t' -v node="$survivor" '$2 == node && $3 == "Running" {print $1; exit}')"
    if [[ -n "$replacement" ]]; then break; fi
  fi
  sleep 2
done
test -n "$replacement"
test -n "$deletion_timestamp"
replacement_uid="$("${k[@]}" -n mini-ai-node-failure get pod "$replacement" -o jsonpath='{.metadata.uid}')"
replacement_node="$("${k[@]}" -n mini-ai-node-failure get pod "$replacement" -o jsonpath='{.spec.nodeName}')"
test -n "$replacement_uid" && test "$replacement_uid" != "$initial_uid"
test "$replacement_node" = "$survivor"
test "$("${k[@]}" -n mini-ai-node-failure get job failure-recovery -o jsonpath='{.metadata.uid}')" = "$job_uid"
running_count="$("${k[@]}" -n mini-ai-node-failure get pods -l job-name=failure-recovery -o json \
  | python3 -c 'import json,sys; print(sum(1 for pod in json.load(sys.stdin)["items"] if pod.get("status", {}).get("phase") == "Running" and not pod.get("metadata", {}).get("deletionTimestamp")))')"
test "$running_count" -eq 1
echo "Replacement pod $replacement/$replacement_uid is Running on $survivor; the old Pod is terminating and one non-terminating GPU Pod remains."

docker start "${cluster}-worker" >/dev/null
victim_stopped=false
"${k[@]}" wait --for=condition=Ready "node/$victim" --timeout=180s
old_uid_present=true
for _ in $(seq 1 90); do
  current_uid="$("${k[@]}" -n mini-ai-node-failure get pod "$initial_pod" -o jsonpath='{.metadata.uid}' 2>/dev/null || true)"
  if [[ -z "$current_uid" ]]; then
    old_uid_present=false
    break
  fi
  sleep 2
done
test "$old_uid_present" = false
test "$("${k[@]}" -n mini-ai-node-failure get job failure-recovery -o jsonpath='{.metadata.uid}')" = "$job_uid"
running_count="$("${k[@]}" -n mini-ai-node-failure get pods -l job-name=failure-recovery -o json \
  | python3 -c 'import json,sys; print(sum(1 for pod in json.load(sys.stdin)["items"] if pod.get("status", {}).get("phase") == "Running" and not pod.get("metadata", {}).get("deletionTimestamp")))')"
test "$running_count" -eq 1
"${k[@]}" -n mini-ai-node-failure get jobs,pods -o wide
echo "kind worker failure acceptance passed: NotReady observed, Job recovered on the other worker, and no duplicate active GPU pod appeared."
