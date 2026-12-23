#!/usr/bin/env bash
set -euo pipefail

: "${CI_KIND_NODE_IMAGE:?Set the kind node image}"
: "${CI_JOB_IMAGE:?Set a small workload image}"

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"
kubectl_bin="${KUBECTL:-kubectl}"
lab="$(mktemp -d)"
cluster="mini-ai-controller-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
kubeconfig="$lab/kubeconfig"
started=false
metrics_forward_pid=

cleanup() {
  local result=$?
  trap - EXIT
  if (( result != 0 )) && [[ -s "$kubeconfig" ]]; then
    "$kubectl_bin" --kubeconfig "$kubeconfig" -n mini-ai-platform get gpuworkloads,jobs,deployments,pods -o wide || true
    "$kubectl_bin" --kubeconfig "$kubeconfig" -n mini-ai-platform logs deployment/mini-ai-platform-controller --all-pods --tail=80 || true
  fi
  if [[ -n "$metrics_forward_pid" ]]; then kill "$metrics_forward_pid" 2>/dev/null || true; fi
  if "$started"; then kind delete cluster --name "$cluster" --kubeconfig "$kubeconfig" || true; fi
  rm -rf -- "$lab"
  exit "$result"
}
trap cleanup EXIT

cat > "$lab/kind.yaml" <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
YAML
started=true
kind create cluster --name "$cluster" --config "$lab/kind.yaml" --kubeconfig "$kubeconfig" \
  --image "$CI_KIND_NODE_IMAGE" --wait 120s
docker image inspect "$CI_JOB_IMAGE" >/dev/null 2>&1 || docker pull --platform=linux/amd64 "$CI_JOB_IMAGE"
docker save --platform=linux/amd64 mini-ai-platform-controller:ci "$CI_JOB_IMAGE" -o "$lab/images.tar"
docker exec -i "${cluster}-control-plane" ctr -n k8s.io images import --platform linux/amd64 - \
  < "$lab/images.tar"

k=("$kubectl_bin" --kubeconfig "$kubeconfig")
"${k[@]}" apply -f deployment/kubernetes/namespace.yaml
"${k[@]}" apply -f deployment/kubernetes/configmap.yaml
"${k[@]}" apply -f deployment/kubernetes/crd/gpuworkload.yaml
sed 's#mini-ai-platform-controller:local#mini-ai-platform-controller:ci#g' deployment/kubernetes/controller.yaml \
  | "${k[@]}" apply -f -
"${k[@]}" -n mini-ai-platform rollout status deployment/mini-ai-platform-controller --timeout=180s
metrics_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
"${k[@]}" -n mini-ai-platform port-forward service/mini-ai-platform-controller-metrics \
  "${metrics_port}:9090" >"$lab/metrics-port-forward.log" 2>&1 &
metrics_forward_pid=$!
metrics_body=
for _ in $(seq 1 40); do
  metrics_body="$(curl -fsS "http://127.0.0.1:${metrics_port}/metrics" 2>/dev/null || true)"
  if [[ -n "$metrics_body" ]]; then break; fi
  sleep 0.25
done
[[ "$metrics_body" == *"mini_ai_controller_ready 1"* ]]
[[ "$metrics_body" == *"mini_ai_controller_reconcile_errors_total"* ]]
echo "Controller Service scrape passed: ready=1 and reconcile error counter is present."
"${k[@]}" apply -f - <<'YAML'
apiVersion: v1
kind: ServiceAccount
metadata:
  name: mini-ai-platform-api-test
  namespace: mini-ai-platform
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: mini-ai-platform-api-test
  namespace: mini-ai-platform
rules:
  - apiGroups: [platform.mini-ai.io]
    resources: [gpuworkloads]
    verbs: [get, list, create, patch]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: mini-ai-platform-api-test
  namespace: mini-ai-platform
subjects:
  - kind: ServiceAccount
    name: mini-ai-platform-api-test
    namespace: mini-ai-platform
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: mini-ai-platform-api-test
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: mini-ai-platform-api-test-node-reader
rules:
  - apiGroups: [""]
    resources: [nodes]
    verbs: [get, list]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: mini-ai-platform-api-test-node-reader
subjects:
  - kind: ServiceAccount
    name: mini-ai-platform-api-test
    namespace: mini-ai-platform
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: mini-ai-platform-api-test-node-reader
YAML

task_id_job="11111111-1111-4111-8111-111111111111"
task_id_deployment="22222222-2222-4222-8222-222222222222"
cat > "$lab/job.yaml" <<YAML
apiVersion: platform.mini-ai.io/v1alpha1
kind: GpuWorkload
metadata:
  name: acceptance-job
  namespace: mini-ai-platform
  labels:
    app.kubernetes.io/managed-by: mini-ai-platform
    mini-ai-platform-task: $task_id_job
spec:
  taskId: $task_id_job
  targetKind: Job
  gpuCount: 1
  gpuResource: example.test/mock-gpu
  workloadTemplate:
    apiVersion: batch/v1
    kind: Job
    metadata: {name: ignored}
    spec:
      backoffLimit: 0
      template:
        spec:
          restartPolicy: Never
          containers:
            - name: worker
              image: $CI_JOB_IMAGE
              command: ["/bin/sh", "-c", "sleep 3600"]
              resources:
                requests: {example.test/mock-gpu: 1}
                limits: {example.test/mock-gpu: 1}
YAML
cat > "$lab/deployment.yaml" <<YAML
apiVersion: platform.mini-ai.io/v1alpha1
kind: GpuWorkload
metadata:
  name: acceptance-deployment
  namespace: mini-ai-platform
  labels:
    app.kubernetes.io/managed-by: mini-ai-platform
    mini-ai-platform-task: $task_id_deployment
spec:
  taskId: $task_id_deployment
  targetKind: Deployment
  gpuCount: 1
  gpuResource: example.test/mock-gpu
  workloadTemplate:
    apiVersion: apps/v1
    kind: Deployment
    metadata: {name: ignored}
    spec:
      replicas: 1
      selector:
        matchLabels: {app: acceptance}
      template:
        metadata: {labels: {app: acceptance}}
        spec:
          containers:
            - name: worker
              image: $CI_JOB_IMAGE
              command: ["/bin/sh", "-c", "sleep 3600"]
              resources:
                requests: {example.test/mock-gpu: 1}
                limits: {example.test/mock-gpu: 1}
YAML

"${k[@]}" apply -f "$lab/job.yaml"
"${k[@]}" apply -f "$lab/deployment.yaml"
"${k[@]}" -n mini-ai-platform wait --for=condition=Accepted gpuworkload/acceptance-job --timeout=180s
"${k[@]}" -n mini-ai-platform wait --for=condition=Accepted gpuworkload/acceptance-deployment --timeout=180s
job_uid_before="$("${k[@]}" -n mini-ai-platform get job acceptance-job -o jsonpath='{.metadata.uid}')"
deployment_uid_before="$("${k[@]}" -n mini-ai-platform get deployment acceptance-deployment -o jsonpath='{.metadata.uid}')"
test -n "$job_uid_before" && test -n "$deployment_uid_before"
[[ "$("${k[@]}" -n mini-ai-platform get jobs -l "mini-ai-platform-task=$task_id_job" -o jsonpath='{.items[*].metadata.name}')" == acceptance-job ]]
[[ "$("${k[@]}" -n mini-ai-platform get deployments -l "mini-ai-platform-task=$task_id_deployment" -o jsonpath='{.items[*].metadata.name}')" == acceptance-deployment ]]

"${k[@]}" -n mini-ai-platform rollout restart deployment/mini-ai-platform-controller
"${k[@]}" -n mini-ai-platform rollout status deployment/mini-ai-platform-controller --timeout=180s
[[ "$("${k[@]}" -n mini-ai-platform get job acceptance-job -o jsonpath='{.metadata.uid}')" == "$job_uid_before" ]]
[[ "$("${k[@]}" -n mini-ai-platform get deployment acceptance-deployment -o jsonpath='{.metadata.uid}')" == "$deployment_uid_before" ]]
[[ "$("${k[@]}" -n mini-ai-platform get jobs -l "mini-ai-platform-task=$task_id_job" -o jsonpath='{.items[*].metadata.name}')" == acceptance-job ]]
[[ "$("${k[@]}" -n mini-ai-platform get deployments -l "mini-ai-platform-task=$task_id_deployment" -o jsonpath='{.items[*].metadata.name}')" == acceptance-deployment ]]

"${k[@]}" -n mini-ai-platform patch gpuworkload/acceptance-job --type=merge -p '{"spec":{"cancelRequested":true}}' >/dev/null
"${k[@]}" -n mini-ai-platform wait --for=condition=Canceled gpuworkload/acceptance-job --timeout=180s
"${k[@]}" -n mini-ai-platform wait --for=delete job/acceptance-job --timeout=180s
"${k[@]}" -n mini-ai-platform patch gpuworkload/acceptance-deployment --type=merge -p '{"spec":{"cancelRequested":true}}' >/dev/null
"${k[@]}" -n mini-ai-platform wait --for=condition=Canceled gpuworkload/acceptance-deployment --timeout=180s
"${k[@]}" -n mini-ai-platform wait --for=delete deployment/acceptance-deployment --timeout=180s

if [[ -n "${TEST_DATABASE_URL:-}" ]]; then
  M14_KIND_API_URL="$("${k[@]}" config view --raw -o jsonpath='{.clusters[0].cluster.server}')"
  M14_KIND_TOKEN="$("${k[@]}" -n mini-ai-platform create token mini-ai-platform-api-test --duration=30m)"
  M14_KIND_CA_PEM="$("${k[@]}" config view --raw -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' | base64 -d)"
  export M14_KIND_API_URL M14_KIND_TOKEN M14_KIND_CA_PEM
  cargo test --locked -p mini_ai_platform --test kubernetes_outbox \
    kind_controller_outbox_tracks_job_deployment_and_cancellation -- --ignored --exact
else
  echo "Skipping PostgreSQL-backed controller outbox integration because TEST_DATABASE_URL is unset."
fi

echo "GpuWorkload controller kind acceptance passed: Job, Deployment, restart, status, cancellation, and no duplicate children."
