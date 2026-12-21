#!/usr/bin/env bash
set -euo pipefail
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

psql_fixture() {
  docker run --rm -i --network host --env TEST_DATABASE_URL "$CI_POSTGRES_CLIENT_IMAGE" \
    sh -ec 'exec psql "$TEST_DATABASE_URL" -v ON_ERROR_STOP=1 -v schema="$1" -f -' sh "$schema"
}

cleanup() {
  local result=$?
  trap - EXIT
  [[ -z "$web_pid" ]] || kill "$web_pid" 2>/dev/null || true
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
    verbs: ["get", "list", "create", "delete"]
  - apiGroups: ["apps"]
    resources: ["deployments"]
    verbs: ["get", "list", "create", "delete"]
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
    resources: ["nodes"]
    verbs: ["list"]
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
export MINI_AI_API_URL="$APP_PUBLIC_URL" OIDC_CLI_CLIENT_ID="$E2E_CLI_CLIENT_ID"
MINI_AI_ACCESS_TOKEN="$(curl -fsS --max-time 5 -X POST "$OIDC_ISSUER_URL/protocol/openid-connect/token" \
  --data-urlencode grant_type=password --data-urlencode "client_id=$E2E_CLI_CLIENT_ID" \
  --data-urlencode 'scope=openid profile' \
  --data-urlencode "username=$E2E_ADMIN_USERNAME" --data-urlencode "password=$E2E_ADMIN_PASSWORD" \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["access_token"])')"
export MINI_AI_ACCESS_TOKEN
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
grep -q '^status: RUNNING$' <<<"$status_output"
[[ "$("${k[@]}" -n "$E2E_JOB_NAMESPACE" get jobs -l "mini-ai-platform-task=$task_id" -o name | wc -l)" -eq 1 ]]
printf 'CLI YAML submit, idempotent replay, status lookup and single Job checks passed.\n'
