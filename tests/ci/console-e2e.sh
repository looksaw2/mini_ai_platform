#!/usr/bin/env bash
set -euo pipefail
trap 'result=$?; printf "console-e2e failed near line %s (exit %s)\\n" "$LINENO" "$result" >&2' ERR
cd "$(dirname "$0")/../.."
: "${TEST_DATABASE_URL:?Set a disposable PostgreSQL test database}"
: "${CI_KIND_NODE_IMAGE:?Set the kind node image}"
: "${CI_KEYCLOAK_IMAGE:?Set the Keycloak image}"
: "${CI_JOB_IMAGE:?Set the CPU test workload image}"
: "${CI_POSTGRES_CLIENT_IMAGE:?Set the PostgreSQL client image}"

api_binary="$(realpath "${CARGO_TARGET_DIR:-target}/debug/mini_ai_platform")"
test -x "$api_binary"
test -x web/node_modules/.bin/playwright
for executable in docker kind curl python3; do command -v "$executable" >/dev/null; done
export E2E_KUBECTL="${E2E_KUBECTL:-$(command -v kubectl)}"
command -v "$E2E_KUBECTL" >/dev/null

lab="$(mktemp -d)"
suffix="$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
name="mini-ai-ci-$suffix"
schema="console_ci_$suffix"
keycloak="keycloak-$name"
kubeconfig="$lab/kubeconfig"
schema_created=false
kind_started=false
keycloak_started=false
api_pid=
web_pid=
forward_pid=

psql_fixture() {
  docker run --rm -i --network host --env TEST_DATABASE_URL "$CI_POSTGRES_CLIENT_IMAGE" \
    sh -ec 'exec psql "$TEST_DATABASE_URL" -v ON_ERROR_STOP=1 -v schema="$1" -f -' sh "$schema"
}

cleanup() {
  local result=$?
  trap - EXIT
  [[ -z "$web_pid" ]] || kill "$web_pid" 2>/dev/null || true
  [[ -z "$forward_pid" ]] || kill "$forward_pid" 2>/dev/null || true
  [[ -z "$api_pid" ]] || kill "$api_pid" 2>/dev/null || true
  if (( result != 0 )); then
    for log in "$lab/api.log" "$lab/web.log"; do
      [[ ! -f "$log" ]] || tail -n 60 "$log"
    done
    if "$keycloak_started"; then docker logs --tail 40 "$keycloak" 2>&1 || true; fi
    if "$kind_started" && [[ -s "$kubeconfig" ]]; then
      "$E2E_KUBECTL" --kubeconfig "$kubeconfig" -n console-jobs get jobs,pods || true
    fi
  fi
  if "$keycloak_started"; then docker rm -f "$keycloak" >/dev/null || true; fi
  if "$kind_started"; then kind delete cluster --name "$name" --kubeconfig "$kubeconfig" || true; fi
  if "$schema_created"; then
    psql_fixture <<'SQL' || true
DROP SCHEMA :"schema" CASCADE;
SQL
  fi
  rm -rf -- "$lab"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

export E2E_KUBECONFIG="$kubeconfig" E2E_JOB_NAMESPACE=console-jobs E2E_JOB_CLUSTER=kind-console E2E_KIND_NAME="$name"
export E2E_GPU_RESOURCE=example.test/mock-gpu E2E_JOB_BACKOFF_LIMIT=1 E2E_SCHEDULER_NAME=default-scheduler
export SIM_GPU_RESOURCE="$E2E_GPU_RESOURCE"
k=("$E2E_KUBECTL" --kubeconfig "$kubeconfig")
cat > "$lab/kind.yaml" <<'YAML'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
  - role: worker
  - role: worker
YAML
kind_started=true
kind create cluster --name "$name" --config "$lab/kind.yaml" --kubeconfig "$kubeconfig" \
  --image "$CI_KIND_NODE_IMAGE" --wait 120s
"${k[@]}" patch node "$name-worker" --subresource=status --type=merge -p \
  '{"status":{"capacity":{"example.test/mock-gpu":"4"},"allocatable":{"example.test/mock-gpu":"4"}}}'
"${k[@]}" patch node "$name-worker2" --subresource=status --type=merge -p \
  '{"status":{"capacity":{"example.test/mock-gpu":"2"},"allocatable":{"example.test/mock-gpu":"2"}}}'
docker image inspect "$CI_JOB_IMAGE" >/dev/null 2>&1 || docker pull --platform=linux/amd64 "$CI_JOB_IMAGE"
docker save --platform=linux/amd64 "$CI_JOB_IMAGE" -o "$lab/workload.tar"
for node in "$name-worker" "$name-worker2"; do
  docker exec -i "$node" ctr -n k8s.io images import --platform linux/amd64 - < "$lab/workload.tar"
done

"${k[@]}" apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata:
  name: console-jobs
---
apiVersion: v1
kind: ServiceAccount
metadata:
  name: console-api
  namespace: console-jobs
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: console-jobs
  namespace: console-jobs
rules:
  - apiGroups: ["batch"]
    resources: ["jobs"]
    verbs: ["get", "list", "watch", "create", "patch", "delete"]
  - apiGroups: ["batch"]
    resources: ["cronjobs"]
    verbs: ["get", "list", "watch", "create", "patch", "delete"]
  - apiGroups: ["apps"]
    resources: ["deployments", "replicasets", "statefulsets", "daemonsets"]
    verbs: ["get", "list", "watch", "create", "delete", "patch"]
  - apiGroups: [""]
    resources: ["pods", "configmaps", "events"]
    verbs: ["get", "list", "watch"]
  - apiGroups: [""]
    resources: ["services"]
    verbs: ["get", "list"]
  - apiGroups: [""]
    resources: ["pods"]
    verbs: ["create", "patch"]
  - apiGroups: [""]
    resources: ["pods/eviction"]
    verbs: ["create"]
  - apiGroups: [""]
    resources: ["configmaps"]
    verbs: ["create", "patch", "delete"]
  - apiGroups: [""]
    resources: ["pods/log"]
    verbs: ["get"]
  - apiGroups: [""]
    resources: ["pods/exec", "pods/attach", "pods/portforward"]
    verbs: ["get", "create"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: console-jobs
  namespace: console-jobs
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: Role
  name: console-jobs
subjects:
  - kind: ServiceAccount
    name: console-api
    namespace: console-jobs
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: console-test-nodes
rules:
  - apiGroups: [""]
    resources: ["nodes", "namespaces"]
    verbs: ["get", "list", "watch", "patch"]
  - apiGroups: [""]
    resources: ["pods"]
    verbs: ["get", "list", "watch"]
  - apiGroups: [""]
    resources: ["pods/eviction"]
    verbs: ["create"]
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: console-test-nodes
roleRef:
  apiGroup: rbac.authorization.k8s.io
  kind: ClusterRole
  name: console-test-nodes
subjects:
  - kind: ServiceAccount
    name: console-api
    namespace: console-jobs
YAML

psql_fixture <<'SQL'
CREATE SCHEMA :"schema";
SQL
schema_created=true
web_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
export WEB_HOST=127.0.0.1 WEB_PORT="$web_port"
export APP_PUBLIC_URL="http://$WEB_HOST:$WEB_PORT" E2E_WEB_BASE_URL="http://$WEB_HOST:$WEB_PORT"
export DATABASE_URL="$TEST_DATABASE_URL" DB_SCHEMA="$schema" BIND_ADDR=127.0.0.1:0
export MINI_AI_DISABLE_DOTENV=1 OIDC_CLIENT_ID=mini-ai-console OIDC_ADMIN_GROUP=/gpu-admins OIDC_GROUPS_CLAIM=groups
export E2E_ADMIN_USERNAME=gpu-admin E2E_CLI_CLIENT_ID=mini-ai-cli
OIDC_CLIENT_SECRET="$(python3 -c 'import secrets; print(secrets.token_urlsafe(24))')"
E2E_ADMIN_PASSWORD="$(python3 -c 'import secrets; print(secrets.token_urlsafe(24))')"
export OIDC_CLIENT_SECRET E2E_ADMIN_PASSWORD
python3 - "$lab/mini-ai-realm.json" <<'PY'
import json
import os
import sys
from pathlib import Path

env = os.environ
config = {
    "realm": "mini-ai", "enabled": True, "registrationAllowed": True, "sslRequired": "external",
    "groups": [{"name": env["OIDC_ADMIN_GROUP"].lstrip("/")}],
    "users": [{
        "username": env["E2E_ADMIN_USERNAME"], "firstName": "GPU", "lastName": "Admin",
        "email": "gpu-admin@example.test", "emailVerified": True, "enabled": True,
        "groups": [env["OIDC_ADMIN_GROUP"]],
        "credentials": [{"type": "password", "value": env["E2E_ADMIN_PASSWORD"]}],
    }],
    "clients": [
        {
            "clientId": env["OIDC_CLIENT_ID"], "protocol": "openid-connect", "enabled": True,
            "publicClient": False, "secret": env["OIDC_CLIENT_SECRET"], "standardFlowEnabled": True,
            "directAccessGrantsEnabled": False,
            "redirectUris": [env["APP_PUBLIC_URL"] + "/api/v1/auth/callback"],
            "attributes": {"pkce.code.challenge.method": "S256"},
            "protocolMappers": [{
                "name": "groups", "protocol": "openid-connect", "protocolMapper": "oidc-group-membership-mapper",
                "config": {"claim.name": "groups", "full.path": "true", "userinfo.token.claim": "true"},
            }],
        },
        {
            "clientId": env["E2E_CLI_CLIENT_ID"], "protocol": "openid-connect", "enabled": True,
            "publicClient": True, "standardFlowEnabled": False, "directAccessGrantsEnabled": True,
            "attributes": {"oauth2.device.authorization.grant.enabled": "true"},
            "protocolMappers": [{
                "name": "groups", "protocol": "openid-connect", "protocolMapper": "oidc-group-membership-mapper",
                "config": {"claim.name": "groups", "full.path": "true", "userinfo.token.claim": "true"},
            }],
        },
    ],
}
realm = Path(sys.argv[1])
realm.write_text(json.dumps(config))
realm.chmod(0o644)
PY
docker run -d --name "$keycloak" -p 127.0.0.1::8080 \
  --mount "type=bind,src=$lab/mini-ai-realm.json,dst=/opt/keycloak/data/import/mini-ai-realm.json,readonly" \
  "$CI_KEYCLOAK_IMAGE" start-dev --import-realm >/dev/null
keycloak_started=true
export OIDC_ISSUER_URL="http://$(docker port "$keycloak" 8080/tcp)/realms/mini-ai"
wait_for_url() {
  local url=$1
  local pid=${2:-}
  for ((attempt=0; attempt<120; attempt++)); do
    if [[ -n "$pid" ]] && ! kill -0 "$pid" 2>/dev/null; then
      printf 'Process exited while waiting for %s\n' "$url" >&2
      return 1
    fi
    if curl -fsS --max-time 1 "$url" >/dev/null 2>&1; then return; fi
    sleep 1
  done
  printf 'Timed out waiting for %s\n' "$url" >&2
  return 1
}
wait_for_url "$OIDC_ISSUER_URL/.well-known/openid-configuration"
admin_access_token="$(curl -fsS --max-time 5 -X POST "$OIDC_ISSUER_URL/protocol/openid-connect/token" \
  --data-urlencode grant_type=password --data-urlencode "client_id=$E2E_CLI_CLIENT_ID" \
  --data-urlencode 'scope=openid profile' \
  --data-urlencode "username=$E2E_ADMIN_USERNAME" --data-urlencode "password=$E2E_ADMIN_PASSWORD" \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["access_token"])')"
curl -fsS --max-time 5 "$OIDC_ISSUER_URL/protocol/openid-connect/userinfo" \
  -H "Authorization: Bearer $admin_access_token" \
  | python3 -c 'import json,sys; info=json.load(sys.stdin); groups=info.get("groups", []); assert "/gpu-admins" in groups, f"Keycloak userinfo groups missing administrator group: {groups!r}"'
unset admin_access_token

CI_CLUSTER_API_URL="$("${k[@]}" config view --raw -o jsonpath='{.clusters[0].cluster.server}')"
CI_CLUSTER_TOKEN="$("${k[@]}" -n "$E2E_JOB_NAMESPACE" create token console-api --duration=30m)"
CI_CLUSTER_CA="$("${k[@]}" config view --raw -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' | base64 -d)"
export CI_CLUSTER_API_URL CI_CLUSTER_TOKEN CI_CLUSTER_CA
M13_KIND_API_URL="$CI_CLUSTER_API_URL" M13_KIND_TOKEN="$CI_CLUSTER_TOKEN" M13_KIND_CA_PEM="$CI_CLUSTER_CA" \
  cargo test --locked -p mini_ai_platform --test kubernetes_outbox \
    kind_outbox_replays_after_kubernetes_accepts_create_and_delete -- --ignored --exact
SIM_CLUSTERS_JSON="$(python3 - <<'PY'
import json
import os
print(json.dumps({"simulation": {"label": "CI simulation", "schema": os.environ["DB_SCHEMA"],
                                  "initial_nodes": {"node-a": 4, "node-b": 2},
                                  "node_locations": {
                                      "node-a": {"label": "Seattle", "region": "us-west", "latitude": 47.61, "longitude": -122.33},
                                      "node-b": {"label": "Singapore", "region": "ap-southeast", "latitude": 1.35, "longitude": 103.82}
                                  }}}))
PY
)"
KUBE_CLUSTERS_JSON="$(python3 - <<'PY'
import json
import os
env = os.environ
print(json.dumps({env["E2E_JOB_CLUSTER"]: {
    "label": "CI kind", "api_url": env["CI_CLUSTER_API_URL"], "namespace": env["E2E_JOB_NAMESPACE"],
    "scheduler_name": env["E2E_SCHEDULER_NAME"],
    "gpu_resource": env["E2E_GPU_RESOURCE"], "job_image": env["CI_JOB_IMAGE"],
    "job_command": ["/bin/sleep", "600"], "job_backoff_limit": int(env["E2E_JOB_BACKOFF_LIMIT"]),
    "resource_aliases": {"pp": "v1/pods", "dep": "apps/v1/deployments"},
    "resource_columns": {"v1/configmaps": [
        {"name": "GLOBAL", "path": ".metadata.namespace"},
        {"name": "NAME", "path": ".metadata.name", "namespace": env["E2E_JOB_NAMESPACE"], "width": 30, "align": "left"},
        {"name": "OWNER", "path": ".data.owner", "namespace": env["E2E_JOB_NAMESPACE"], "width": 24, "align": "right"},
        {"name": "WIDE", "path": ".metadata.namespace", "namespace": env["E2E_JOB_NAMESPACE"], "wide": True},
        {"name": "HIDDEN", "path": ".metadata.uid", "namespace": env["E2E_JOB_NAMESPACE"], "hidden": True}
    ]},
    "node_locations": {
        f"{env['E2E_KIND_NAME']}-worker": {"label": "Seattle", "region": "us-west", "latitude": 47.61, "longitude": -122.33},
        f"{env['E2E_KIND_NAME']}-worker2": {"label": "Singapore", "region": "ap-southeast", "latitude": 1.35, "longitude": 103.82}
    },
    "token_env": "CI_CLUSTER_TOKEN", "ca_pem_env": "CI_CLUSTER_CA",
}}))
PY
)"
export SIM_CLUSTERS_JSON KUBE_CLUSTERS_JSON SIM_LEGACY_CLUSTER_ID=simulation DEFAULT_CLUSTER_ID=simulation

"$api_binary" > "$lab/api.log" 2>&1 &
api_pid=$!
for ((attempt=0; attempt<100; attempt++)); do
  kill -0 "$api_pid"
  address="$(sed -n 's/^LISTENING //p' "$lab/api.log")"
  if [[ -n "$address" ]]; then break; fi
  sleep .1
done
: "${address:?API did not start}"
export API_TARGET="http://$address"
web_copy="$(node --input-type=module - "$lab" <<'JS'
import { copyProject } from "./web/tests/fixture.mjs";
const project = await copyProject(process.argv[2]);
console.log(project.root);
JS
)"
(cd "$web_copy" && exec node node_modules/vite/bin/vite.js) > "$lab/web.log" 2>&1 &
web_pid=$!
wait_for_url "$APP_PUBLIC_URL/api/v1/auth/session" "$web_pid"
playwright_args=(test tests/e2e/console.spec.ts --trace off)
if [[ -n "${E2E_GREP:-}" ]]; then playwright_args+=(--grep "$E2E_GREP"); fi
(cd web && node node_modules/@playwright/test/cli.js "${playwright_args[@]}")

cli_binary="$(realpath "${CARGO_TARGET_DIR:-target}/debug/mini-ai")"
test -x "$cli_binary"
export MINI_AI_API_URL="$API_TARGET" OIDC_CLI_CLIENT_ID="$E2E_CLI_CLIENT_ID"
MINI_AI_ACCESS_TOKEN="$(curl -fsS --max-time 5 -X POST "$OIDC_ISSUER_URL/protocol/openid-connect/token" \
  --data-urlencode grant_type=password --data-urlencode "client_id=$E2E_CLI_CLIENT_ID" \
  --data-urlencode 'scope=openid profile' \
  --data-urlencode "username=$E2E_ADMIN_USERNAME" --data-urlencode "password=$E2E_ADMIN_PASSWORD" \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["access_token"])')"
export MINI_AI_ACCESS_TOKEN
resource_name="cli-k9s-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
cli_resources="$($cli_binary api-resources --context "$E2E_JOB_CLUSTER")"
grep -q 'configmaps' <<<"$cli_resources"
grep -Eq '^pods[[:space:]].*pp' <<<"$cli_resources"
"$cli_binary" get pp --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -o json >/dev/null
pulse_output="$($cli_binary pulses --context "$E2E_JOB_CLUSTER" 2>"$lab/cli-pulses.err")"
grep -Fq 'Nodes: Ready 3/3' <<<"$pulse_output"
grep -Fq 'Could not list Deployment resources; check deployments list RBAC access.' "$lab/cli-pulses.err"
printf 'CLI Pulses reported live Node state and explained denied workload list access.\n'
can_list_pods="$($cli_binary auth can-i list pods --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -q '^yes$' <<<"$can_list_pods"
cannot_get_secrets="$($cli_binary auth can-i get secrets --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -q '^no$' <<<"$cannot_get_secrets"
printf 'CLI RBAC review confirmed allowed Pod list and not-allowed Secret get.\n'
access_rules="$($cli_binary auth can-i --list --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -Fq 'resources=jobs' <<<"$access_rules"
grep -Fq 'resources=configmaps' <<<"$access_rules"
printf 'CLI RBAC rules listed namespaced Job and ConfigMap permissions.\n'
cat > "$lab/cli-configmap.yaml" <<YAML
apiVersion: v1
kind: ConfigMap
metadata:
  name: $resource_name
  namespace: $E2E_JOB_NAMESPACE
  labels:
    mini-ai-sort-suite: $resource_name
data:
  owner: cli-test
YAML
"$cli_binary" apply --context "$E2E_JOB_CLUSTER" --file "$lab/cli-configmap.yaml" -n "$E2E_JOB_NAMESPACE" >/dev/null
used_by_pod="cli-config-reader-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
"${k[@]}" -n "$E2E_JOB_NAMESPACE" apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: $used_by_pod
spec:
  restartPolicy: Never
  containers:
    - name: reader
      image: $CI_JOB_IMAGE
      command: ["/bin/sleep", "600"]
      volumeMounts:
        - name: model-config
          mountPath: /etc/model
  volumes:
    - name: model-config
      configMap:
        name: $resource_name
YAML
used_by_output="$($cli_binary used-by configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -Fq "ConfigMap/$resource_name" <<<"$used_by_output"
grep -Fq "used-by → Pod/$used_by_pod" <<<"$used_by_output"
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete pod "$used_by_pod" --ignore-not-found --wait=false >/dev/null
printf 'CLI UsedBy found a live Pod mounting the selected ConfigMap.\n'
editor="$lab/mini-ai-edit"
cat > "$editor" <<'SH'
#!/bin/sh
sed -i 's/owner: cli-test/owner: edited-by-cli/' "$1"
SH
chmod +x "$editor"
VISUAL="$editor" EDITOR="$editor" "$cli_binary" edit configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" \
  -n "$E2E_JOB_NAMESPACE" >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get configmap "$resource_name" -o jsonpath='{.data.owner}')" == "edited-by-cli" ]]
copy_name="${resource_name}-copy"
"$cli_binary" copy configmaps "$resource_name" "$copy_name" --context "$E2E_JOB_CLUSTER" \
  -n "$E2E_JOB_NAMESPACE" >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get configmap "$copy_name" -o jsonpath='{.data.owner}')" == "edited-by-cli" ]]
description="$("$cli_binary" describe configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
sorted_configmaps="$("$cli_binary" get configmaps --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" \
  -l "mini-ai-sort-suite=$resource_name" --sort-by .metadata.name -o json)"
python3 -c 'import json,sys; names=[item["metadata"]["name"] for item in json.load(sys.stdin)]; assert names == sorted(names), names' <<<"$sorted_configmaps"
custom_columns="$("$cli_binary" get configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -q '^NAME[[:space:]]\+OWNER$' <<<"$custom_columns"
grep -q "^$resource_name[[:space:]]\+edited-by-cli$" <<<"$custom_columns"
if grep -q 'HIDDEN' <<<"$custom_columns"; then
  printf 'CLI rendered a configured hidden column.\n' >&2
  exit 1
fi
if grep -q 'GLOBAL' <<<"$custom_columns"; then
  printf 'CLI did not select the namespace-specific custom view.\n' >&2
  exit 1
fi
wide_columns="$("$cli_binary" get configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -o wide)"
grep -q '^NAME[[:space:]]\+OWNER[[:space:]]\+WIDE' <<<"$wide_columns"
grep -q "$E2E_JOB_NAMESPACE" <<<"$wide_columns"
if grep -q 'GLOBAL' <<<"$wide_columns"; then
  printf 'CLI wide view leaked the global custom view.\n' >&2
  exit 1
fi
printf 'CLI sorted filtered ConfigMaps and rendered namespace-specific NAME/OWNER columns.\n'
grep -Fq "Name:       $resource_name" <<<"$description"
grep -q '^Events:$' <<<"$description"
events_output="$("$cli_binary" events --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --field-selector type=Warning)"
grep -q '^NAME' <<<"$events_output"
remote_pod="cli-remote-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
forward_pod="cli-forward-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
forward_service="cli-forward-service-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
forward_deployment="cli-forward-deployment-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
"${k[@]}" -n "$E2E_JOB_NAMESPACE" run "$forward_pod" --labels "app=$forward_pod" --image "$CI_JOB_IMAGE" --restart=Never --command -- \
  /bin/sh -ec 'mkdir -p /www; printf "mini-ai-port-forward-ok\n" >/www/index.html; exec httpd -f -p 8080 -h /www' >/dev/null
"${k[@]}" -n "$E2E_JOB_NAMESPACE" wait --for=condition=Ready "pod/$forward_pod" --timeout=30s >/dev/null
forward_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
"$cli_binary" port-forward "pod/$forward_pod" "$forward_port:8080" --context "$E2E_JOB_CLUSTER" \
  -n "$E2E_JOB_NAMESPACE" >"$lab/cli-port-forward.log" 2>&1 &
forward_pid=$!
for _ in {1..100}; do
  if ! kill -0 "$forward_pid" 2>/dev/null; then
    cat "$lab/cli-port-forward.log" >&2
    printf 'CLI port-forward exited before opening the local port.\n' >&2
    exit 1
  fi
  if curl -fsS --max-time 1 "http://127.0.0.1:$forward_port/" >"$lab/forward-response" 2>/dev/null; then break; fi
  sleep .1
done
if ! grep -Fq 'mini-ai-port-forward-ok' "$lab/forward-response"; then
  cat "$lab/cli-port-forward.log" >&2
  printf 'CLI port-forward did not relay HTTP traffic from loopback to the Pod.\n' >&2
  exit 1
fi
kill -INT "$forward_pid"
if wait "$forward_pid"; then
  forward_status=0
else
  forward_status=$?
fi
if [[ "$forward_status" != "0" ]]; then
  cat "$lab/cli-port-forward.log" >&2
  printf 'CLI port-forward did not stop cleanly (status=%s).\n' "$forward_status" >&2
  exit 1
fi
forward_pid=
printf 'CLI Pod port-forward relayed HTTP over loopback and stopped cleanly.\n'
"${k[@]}" -n "$E2E_JOB_NAMESPACE" expose pod "$forward_pod" --name "$forward_service" --port=80 --target-port=8080 >/dev/null
service_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
"$cli_binary" port-forward "service/$forward_service" "$service_port:80" --context "$E2E_JOB_CLUSTER" \
  -n "$E2E_JOB_NAMESPACE" >"$lab/cli-service-port-forward.log" 2>&1 &
forward_pid=$!
for _ in {1..100}; do
  if ! kill -0 "$forward_pid" 2>/dev/null; then
    cat "$lab/cli-service-port-forward.log" >&2
    printf 'CLI Service port-forward exited before opening the local port.\n' >&2
    exit 1
  fi
  if curl -fsS --max-time 1 "http://127.0.0.1:$service_port/" >"$lab/service-forward-response" 2>/dev/null; then break; fi
  sleep .1
done
if ! grep -Fq 'mini-ai-port-forward-ok' "$lab/service-forward-response"; then
  cat "$lab/cli-service-port-forward.log" >&2
  printf 'CLI Service port-forward did not resolve its selected Pod and relay HTTP traffic.\n' >&2
  exit 1
fi
kill -INT "$forward_pid"
if wait "$forward_pid"; then
  service_forward_status=0
else
  service_forward_status=$?
fi
if [[ "$service_forward_status" != "0" ]]; then
  cat "$lab/cli-service-port-forward.log" >&2
  printf 'CLI Service port-forward did not stop cleanly (status=%s).\n' "$service_forward_status" >&2
  exit 1
fi
forward_pid=
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete service "$forward_service" --ignore-not-found --wait=false >/dev/null
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete pod "$forward_pod" --ignore-not-found --wait=false >/dev/null
printf 'CLI Service port-forward resolved a Ready Pod and relayed HTTP over loopback.\n'
"${k[@]}" -n "$E2E_JOB_NAMESPACE" apply -f - >/dev/null <<YAML
apiVersion: apps/v1
kind: Deployment
metadata:
  name: $forward_deployment
  namespace: $E2E_JOB_NAMESPACE
spec:
  replicas: 1
  selector:
    matchLabels:
      app: $forward_deployment
  template:
    metadata:
      labels:
        app: $forward_deployment
    spec:
      containers:
        - name: web
          image: $CI_JOB_IMAGE
          command: ["/bin/sh", "-ec"]
          args: ["mkdir -p /www; printf 'mini-ai-port-forward-workload-ok\\n' >/www/index.html; exec httpd -f -p 8080 -h /www"]
          ports:
            - name: http
              containerPort: 8080
YAML
"${k[@]}" -n "$E2E_JOB_NAMESPACE" wait --for=condition=Available "deployment/$forward_deployment" --timeout=30s >/dev/null
xray_output="$($cli_binary xray deployments "$forward_deployment" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --depth 4)"
grep -Fq "Deployment/$forward_deployment" <<<"$xray_output"
grep -Fq 'selects → ReplicaSet/' <<<"$xray_output"
grep -Fq 'Pod/' <<<"$xray_output"
grep -Fq 'Node/' <<<"$xray_output"
printf 'CLI XRay resolved Deployment, ReplicaSet, Pod and Node through the live API.\n'
workload_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
"$cli_binary" port-forward "deployment/$forward_deployment" "$workload_port:8080" --context "$E2E_JOB_CLUSTER" \
  -n "$E2E_JOB_NAMESPACE" >"$lab/cli-workload-port-forward.log" 2>&1 &
forward_pid=$!
for _ in {1..100}; do
  if ! kill -0 "$forward_pid" 2>/dev/null; then
    cat "$lab/cli-workload-port-forward.log" >&2
    printf 'CLI workload port-forward exited before opening the local port.\n' >&2
    exit 1
  fi
  if curl -fsS --max-time 1 "http://127.0.0.1:$workload_port/" >"$lab/workload-forward-response" 2>/dev/null; then break; fi
  sleep .1
done
if ! grep -Fq 'mini-ai-port-forward-workload-ok' "$lab/workload-forward-response"; then
  cat "$lab/cli-workload-port-forward.log" >&2
  printf 'CLI Deployment port-forward did not resolve its Ready Pod and relay HTTP traffic.\n' >&2
  exit 1
fi
kill -INT "$forward_pid"
if wait "$forward_pid"; then
  workload_forward_status=0
else
  workload_forward_status=$?
fi
if [[ "$workload_forward_status" != "0" ]]; then
  cat "$lab/cli-workload-port-forward.log" >&2
  printf 'CLI Deployment port-forward did not stop cleanly (status=%s).\n' "$workload_forward_status" >&2
  exit 1
fi
forward_pid=
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete deployment "$forward_deployment" --ignore-not-found --wait=false >/dev/null
printf 'CLI Deployment port-forward resolved a Ready Pod and relayed HTTP over loopback.\n'
"${k[@]}" -n "$E2E_JOB_NAMESPACE" run "$remote_pod" --image "$CI_JOB_IMAGE" --restart=Never --command -- /bin/sh -c 'sleep 2; echo mini-ai-attach-ok; sleep 600' >/dev/null
"${k[@]}" -n "$E2E_JOB_NAMESPACE" wait --for=condition=Ready "pod/$remote_pod" --timeout=30s >/dev/null
if remote_output="$("$cli_binary" exec "$remote_pod" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -c "$remote_pod" --stdin -- /bin/sh -c 'printf mini-ai-exec-ok; exit 7' 2>&1)"; then
  remote_status=0
else
  remote_status=$?
fi
if [[ "$remote_status" != "7" ]] || ! grep -Fq 'mini-ai-exec-ok' <<<"$remote_output"; then
  printf 'CLI exec did not preserve output and exit status (status=%s):\n%s\n' "$remote_status" "$remote_output" >&2
  exit 1
fi
stdin_output="$(printf 'mini-ai-stdin-ok\n' | "$cli_binary" exec "$remote_pod" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -c "$remote_pod" --stdin -- /bin/sh -c 'IFS= read -r input; printf "received:%s" "$input"')"
grep -Fq 'received:mini-ai-stdin-ok' <<<"$stdin_output"
attach_log="$lab/cli-attach.log"
"$cli_binary" attach "$remote_pod" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -c "$remote_pod" >"$attach_log" 2>&1 &
attach_pid=$!
for _ in {1..80}; do
  if grep -Fq 'mini-ai-attach-ok' "$attach_log"; then break; fi
  if ! kill -0 "$attach_pid" 2>/dev/null; then break; fi
  sleep .1
done
if ! grep -Fq 'mini-ai-attach-ok' "$attach_log"; then
  kill -TERM "$attach_pid" 2>/dev/null || true
  wait "$attach_pid" 2>/dev/null || true
  cat "$attach_log" >&2
  printf 'CLI attach did not receive the container output.\n' >&2
  exit 1
fi
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete pod "$remote_pod" --ignore-not-found --wait=false >/dev/null
if wait "$attach_pid"; then
  attach_status=0
else
  attach_status=$?
fi
if [[ "$attach_status" != "0" ]]; then
  cat "$attach_log" >&2
  printf 'CLI attach did not close cleanly after deleting its Pod (status=%s).\n' "$attach_status" >&2
  exit 1
fi
resource_json="$("$cli_binary" get configmaps "$resource_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -o json)"
python3 -c 'import json,sys; assert json.load(sys.stdin)["data"]["owner"] == "edited-by-cli"' <<<"$resource_json"
watch_name="cli-watch-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
watch_output="$lab/cli-watch.log"
"$cli_binary" get configmaps --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -w >"$watch_output" 2>&1 &
watch_pid=$!
for _ in {1..50}; do
  if ! kill -0 "$watch_pid" 2>/dev/null; then
    cat "$watch_output" >&2
    printf 'CLI native watch exited before the resource change.\n' >&2
    exit 1
  fi
  sleep .1
done
"${k[@]}" -n "$E2E_JOB_NAMESPACE" create configmap "$watch_name" --from-literal=source=cli-watch >/dev/null
for _ in {1..100}; do
  if grep -Fq "$watch_name" "$watch_output"; then break; fi
  sleep .1
done
if ! grep -Fq "$watch_name" "$watch_output"; then
  kill -TERM "$watch_pid" 2>/dev/null || true
  wait "$watch_pid" 2>/dev/null || true
  cat "$watch_output" >&2
  printf 'CLI native watch did not receive the ConfigMap event.\n' >&2
  exit 1
fi
kill -TERM "$watch_pid" 2>/dev/null || true
wait "$watch_pid" 2>/dev/null || true
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete configmap "$watch_name" --ignore-not-found --wait=false >/dev/null
declined_delete="$(printf 'n\n' | "$cli_binary" delete configmaps "$resource_name" "$copy_name" \
  --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -Fq '2 object(s)' <<<"$declined_delete"
grep -Fq 'Delete canceled.' <<<"$declined_delete"
[[ -n "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get configmap "$resource_name" --ignore-not-found)" ]]
"$cli_binary" delete configmaps "$resource_name" "$copy_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get configmap "$resource_name" --ignore-not-found)" == "" ]]
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get configmap "$copy_name" --ignore-not-found)" == "" ]]
scale_name="cli-scale-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
cat > "$lab/cli-scale-deployment.yaml" <<YAML
apiVersion: apps/v1
kind: Deployment
metadata:
  name: $scale_name
  namespace: $E2E_JOB_NAMESPACE
spec:
  replicas: 1
  selector:
    matchLabels:
      app: $scale_name
  template:
    metadata:
      labels:
        app: $scale_name
    spec:
      containers:
        - name: app
          image: $CI_JOB_IMAGE
          command: ["/bin/sleep", "600"]
YAML
"$cli_binary" apply --context "$E2E_JOB_CLUSTER" --file "$lab/cli-scale-deployment.yaml" -n "$E2E_JOB_NAMESPACE" >/dev/null
"$cli_binary" scale deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --replicas 2 >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get deployment "$scale_name" -o jsonpath='{.spec.replicas}')" == "2" ]]
"$cli_binary" restart deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" >/dev/null
[[ -n "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get deployment "$scale_name" -o 'jsonpath={.spec.template.metadata.annotations.kubectl\.kubernetes\.io/restartedAt}')" ]]
"${k[@]}" -n "$E2E_JOB_NAMESPACE" rollout status "deployment/$scale_name" --timeout=60s >/dev/null
rollout_history="$("$cli_binary" rollout history deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
grep -Fq 'REVISION' <<<"$rollout_history"
grep -Fq 'cli-scale-' <<<"$rollout_history"
revision_one="$("$cli_binary" rollout history deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --revision 1)"
grep -Fq "$CI_JOB_IMAGE" <<<"$revision_one"
"$cli_binary" rollout undo deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --to-revision 1 >/dev/null
[[ -z "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get deployment "$scale_name" -o 'jsonpath={.spec.template.metadata.annotations.kubectl\.kubernetes\.io/restartedAt}')" ]]
stateful_name="cli-stateful-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
cat > "$lab/cli-statefulset.yaml" <<YAML
apiVersion: apps/v1
kind: StatefulSet
metadata:
  name: $stateful_name
  namespace: $E2E_JOB_NAMESPACE
spec:
  serviceName: $stateful_name
  replicas: 1
  selector:
    matchLabels:
      app: $stateful_name
  template:
    metadata:
      labels:
        app: $stateful_name
    spec:
      containers:
        - name: app
          image: $CI_JOB_IMAGE
          command: ["/bin/sleep", "600"]
YAML
"$cli_binary" apply --context "$E2E_JOB_CLUSTER" --file "$lab/cli-statefulset.yaml" -n "$E2E_JOB_NAMESPACE" >/dev/null
"$cli_binary" scale statefulsets "$stateful_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --replicas 2 >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get statefulset "$stateful_name" -o jsonpath='{.spec.replicas}')" == "2" ]]
"$cli_binary" restart statefulsets "$stateful_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" >/dev/null
[[ -n "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get statefulset "$stateful_name" -o 'jsonpath={.spec.template.metadata.annotations.kubectl\.kubernetes\.io/restartedAt}')" ]]
daemon_name="cli-daemon-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
cat > "$lab/cli-daemonset.yaml" <<YAML
apiVersion: apps/v1
kind: DaemonSet
metadata:
  name: $daemon_name
  namespace: $E2E_JOB_NAMESPACE
spec:
  selector:
    matchLabels:
      app: $daemon_name
  template:
    metadata:
      labels:
        app: $daemon_name
    spec:
      containers:
        - name: app
          image: $CI_JOB_IMAGE
          command: ["/bin/sleep", "600"]
YAML
"$cli_binary" apply --context "$E2E_JOB_CLUSTER" --file "$lab/cli-daemonset.yaml" -n "$E2E_JOB_NAMESPACE" >/dev/null
"$cli_binary" restart daemonsets "$daemon_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" >/dev/null
[[ -n "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get daemonset "$daemon_name" -o 'jsonpath={.spec.template.metadata.annotations.kubectl\.kubernetes\.io/restartedAt}')" ]]
"$cli_binary" delete deployments "$scale_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get deployment "$scale_name" --ignore-not-found)" == "" ]]
"$cli_binary" delete statefulsets "$stateful_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
"$cli_binary" delete daemonsets "$daemon_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
cronjob_name="cli-cron-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
cat > "$lab/cli-cronjob.yaml" <<YAML
apiVersion: batch/v1
kind: CronJob
metadata:
  name: $cronjob_name
  namespace: $E2E_JOB_NAMESPACE
spec:
  schedule: "0 0 1 1 *"
  suspend: true
  jobTemplate:
    metadata:
      labels:
        app: $cronjob_name
    spec:
      template:
        spec:
          restartPolicy: Never
          containers:
            - name: workload
              image: $CI_JOB_IMAGE
              command: ["/bin/sleep", "600"]
YAML
"$cli_binary" apply --context "$E2E_JOB_CLUSTER" --file "$lab/cli-cronjob.yaml" -n "$E2E_JOB_NAMESPACE" >/dev/null
triggered="$($cli_binary trigger cronjobs "$cronjob_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE")"
triggered_job="$(awk '{print $3}' <<<"$triggered" | cut -d/ -f2)"
[[ "$triggered_job" == "$cronjob_name"-* ]]
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get job "$triggered_job" -o jsonpath='{.metadata.ownerReferences[0].name}')" == "$cronjob_name" ]]
"$cli_binary" delete jobs "$triggered_job" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
"$cli_binary" delete cronjobs "$cronjob_name" --context "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" -y >/dev/null
node_name="${E2E_KIND_NAME}-worker"
"$cli_binary" cordon "$node_name" --context "$E2E_JOB_CLUSTER" >/dev/null
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" == "true" ]]
"$cli_binary" uncordon "$node_name" --context "$E2E_JOB_CLUSTER" >/dev/null
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" != "true" ]]
drain_pod="cli-drain-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
"${k[@]}" -n "$E2E_JOB_NAMESPACE" apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: $drain_pod
  namespace: $E2E_JOB_NAMESPACE
spec:
  nodeName: $node_name
  terminationGracePeriodSeconds: 0
  restartPolicy: Never
  containers:
    - name: drain-test
      image: $CI_JOB_IMAGE
      command: ["/bin/sleep", "600"]
      volumeMounts:
        - name: scratch
          mountPath: /scratch
  volumes:
    - name: scratch
      emptyDir: {}
YAML
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pod "$drain_pod" -o jsonpath='{.spec.nodeName}')" == "$node_name" ]]
if unsafe_drain="$("$cli_binary" drain "$node_name" --context "$E2E_JOB_CLUSTER" 2>&1)"; then
  echo 'drain unexpectedly accepted an unmanaged Pod without --force' >&2
  exit 1
else
  unsafe_drain_status=$?
fi
[[ "$unsafe_drain_status" != 0 ]]
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" != "true" ]]
if emptydir_drain="$("$cli_binary" drain "$node_name" --context "$E2E_JOB_CLUSTER" --force 2>&1)"; then
  echo 'drain unexpectedly accepted an emptyDir Pod without --delete-emptydir-data' >&2
  exit 1
else
  emptydir_drain_status=$?
fi
[[ "$emptydir_drain_status" != 0 ]]
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" != "true" ]]
drain_report="$("$cli_binary" drain "$node_name" --context "$E2E_JOB_CLUSTER" --force --delete-emptydir-data)"
python3 -c 'import json,sys; report=json.load(sys.stdin); assert report["cordoned"] is True; assert f"{sys.argv[1]}/{sys.argv[2]}" in report["evicted"]; assert not report["blocked"]' "$E2E_JOB_NAMESPACE" "$drain_pod" <<<"$drain_report"
for _ in {1..50}; do
  if [[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pod "$drain_pod" --ignore-not-found)" == "" ]]; then break; fi
  sleep .1
done
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pod "$drain_pod" --ignore-not-found)" == "" ]]
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" == "true" ]]
"$cli_binary" uncordon "$node_name" --context "$E2E_JOB_CLUSTER" >/dev/null
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" != "true" ]]
pdb_pod="cli-drain-pdb-$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
pdb_name="${pdb_pod}-guard"
"${k[@]}" -n "$E2E_JOB_NAMESPACE" apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Pod
metadata:
  name: $pdb_pod
  namespace: $E2E_JOB_NAMESPACE
  labels:
    drain-pdb-case: $pdb_pod
spec:
  nodeName: $node_name
  terminationGracePeriodSeconds: 0
  restartPolicy: Never
  containers:
    - name: drain-test
      image: $CI_JOB_IMAGE
      command: ["/bin/sleep", "600"]
---
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata:
  name: $pdb_name
  namespace: $E2E_JOB_NAMESPACE
spec:
  minAvailable: 1
  selector:
    matchLabels:
      drain-pdb-case: $pdb_pod
YAML
"${k[@]}" -n "$E2E_JOB_NAMESPACE" wait --for=condition=Ready "pod/$pdb_pod" --timeout=30s >/dev/null
for _ in {1..100}; do
  if [[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pdb "$pdb_name" -o jsonpath='{.status.disruptionsAllowed}')" == "0" ]]; then break; fi
  sleep .1
done
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pdb "$pdb_name" -o jsonpath='{.status.disruptionsAllowed}')" == "0" ]]
pdb_report="$("$cli_binary" drain "$node_name" --context "$E2E_JOB_CLUSTER" --force)"
python3 -c 'import json,sys; report=json.load(sys.stdin); assert report["cordoned"] is True; assert any(entry.get("pod")==f"{sys.argv[1]}/{sys.argv[2]}" and entry.get("reason")=="PodDisruptionBudget" for entry in report["blocked"])' "$E2E_JOB_NAMESPACE" "$pdb_pod" <<<"$pdb_report"
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pod "$pdb_pod" -o jsonpath='{.metadata.name}')" == "$pdb_pod" ]]
"${k[@]}" -n "$E2E_JOB_NAMESPACE" delete pdb "$pdb_name" --wait=true >/dev/null
pdb_drain_report="$("$cli_binary" drain "$node_name" --context "$E2E_JOB_CLUSTER" --force)"
python3 -c 'import json,sys; report=json.load(sys.stdin); assert f"{sys.argv[1]}/{sys.argv[2]}" in report["evicted"]; assert not report["blocked"]' "$E2E_JOB_NAMESPACE" "$pdb_pod" <<<"$pdb_drain_report"
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pod "$pdb_pod" --ignore-not-found)" == "" ]]
"$cli_binary" uncordon "$node_name" --context "$E2E_JOB_CLUSTER" >/dev/null
[[ "$("${k[@]}" get node "$node_name" -o jsonpath='{.spec.unschedulable}')" != "true" ]]
printf 'CLI resources, describe/events, exec/attach, apply/edit/copy, get, native watch, Deployment/StatefulSet scale, Deployment/StatefulSet/DaemonSet restart, Deployment rollout history/undo, CronJob trigger, safe drain, PDB blocking/retry and delete checks passed.\n'
cat > "$lab/cli-job.yaml" <<YAML
apiVersion: batch/v1
kind: Job
metadata:
  name: cli-workload
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: workload
          image: $CI_JOB_IMAGE
          command: ["/bin/sleep"]
          args: ["600"]
          resources:
            requests:
              $E2E_GPU_RESOURCE: 1
            limits:
              $E2E_GPU_RESOURCE: 1
YAML
request_id=9e3284f0-7314-42a4-980a-b38145284b11
submission="$("$cli_binary" submit --cluster "$E2E_JOB_CLUSTER" --file "$lab/cli-job.yaml" --request-id "$request_id")"
task_id="$(sed -n 's/^id: //p' <<<"$submission")"
[[ "$task_id" =~ ^[0-9a-f-]{36}$ ]]
replay="$("$cli_binary" submit --cluster "$E2E_JOB_CLUSTER" --file "$lab/cli-job.yaml" --request-id "$request_id")"
[[ "$(sed -n 's/^id: //p' <<<"$replay")" == "$task_id" ]]
status_output=
for ((attempt=0; attempt<30; attempt++)); do
  status_output="$("$cli_binary" status --cluster "$E2E_JOB_CLUSTER" --task "$task_id")"
  if grep -q '^status: RUNNING$' <<<"$status_output"; then break; fi
  sleep 1
done
if ! grep -q '^status: RUNNING$' <<<"$status_output"; then
  printf 'CLI task status did not reach RUNNING:\n%s\n' "$status_output" >&2
  "${k[@]}" -n "$E2E_JOB_NAMESPACE" get jobs,pods -l "mini-ai-platform-task=$task_id" -o yaml >&2 || true
  exit 1
fi
task_list_json="$("$cli_binary" tasks list --cluster "$E2E_JOB_CLUSTER" --status RUNNING --name cli-workload --sort name --order asc --json)"
python3 -c 'import json,sys; body=json.load(sys.stdin); matches=[task for task in body["items"] if task["id"] == sys.argv[1]]; assert len(matches) == 1 and matches[0]["status"] == "RUNNING"' "$task_id" <<<"$task_list_json"
task_detail_json="$("$cli_binary" tasks describe "$task_id" --cluster "$E2E_JOB_CLUSTER" --json)"
python3 -c 'import json,sys; body=json.load(sys.stdin); assert body["task"]["id"] == sys.argv[1]; assert body["task"]["job_uid"]; assert body["attempts"]; assert body["transitions"]' "$task_id" <<<"$task_detail_json"
job_names="$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get jobs -l "mini-ai-platform-task=$task_id" -o name)"
job_count="$(grep -c . <<<"$job_names" || true)"
if [[ "$job_count" -ne 1 ]]; then
  printf 'Expected exactly one CLI-managed Job, got %s:\n%s\n' "$job_count" "$job_names" >&2
  exit 1
fi
pod_name="$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get pods -l "mini-ai-platform-task=$task_id" -o jsonpath='{.items[0].metadata.name}')"
"$cli_binary" logs "$pod_name" --cluster "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --container workload --tail 10 >/dev/null
all_container_logs="$("$cli_binary" logs "$pod_name" --cluster "$E2E_JOB_CLUSTER" -n "$E2E_JOB_NAMESPACE" --all-containers --tail 10)"
grep -q -- '--- container: workload ---' <<<"$all_container_logs"
printf 'CLI YAML submit, idempotent replay, status, paged task list, persisted task detail, single Job and single/all-container Pod logs checks passed.\n'
