#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$repo_root"
for executable in docker curl python3; do command -v "$executable" >/dev/null; done
test -x web/node_modules/.bin/playwright

lab="$(mktemp -d)"
suffix="$(python3 -c 'import secrets; print(secrets.token_hex(4))')"
project="mini-ai-compose-e2e-$suffix"
port="$(python3 - <<'PY'
import socket
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
)"
env_file="$lab/compose.env"
compose=(docker compose --project-name "$project" --env-file "$env_file" --file deployment/docker/compose.yaml)

cleanup() {
  local result=$?
  trap - EXIT
  if (( result != 0 )); then
    "${compose[@]}" ps || true
    for service in api web postgres; do
      "${compose[@]}" logs --no-color --tail=60 "$service" 2>/dev/null || true
    done
  fi
  "${compose[@]}" down --volumes --remove-orphans || true
  rm -rf -- "$lab"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cat > "$env_file" <<EOF
POSTGRES_DB=mini_ai_e2e
POSTGRES_USER=mini_ai_e2e
POSTGRES_PASSWORD=compose-test-$suffix
DATABASE_URL=postgresql://mini_ai_e2e:compose-test-$suffix@postgres:5432/mini_ai_e2e
WEB_PUBLISHED_PORT=$port
DEFAULT_CLUSTER_ID=simulation
SIM_CLUSTERS_JSON='{"simulation":{"label":"Compose E2E","schema":"public","initial_nodes":{"node-a":4,"node-b":2}}}'
METRICS_ENABLED=true
EOF
chmod 600 "$env_file"

"${compose[@]}" config --quiet
"${compose[@]}" up --detach --build
ready=false
for _ in $(seq 1 90); do
  if "${compose[@]}" exec -T api curl --fail --silent http://127.0.0.1:8080/readyz >/dev/null &&
     curl --fail --silent "http://127.0.0.1:$port/healthz" >/dev/null; then
    ready=true
    break
  fi
  sleep 2
done
if [[ "$ready" != true ]]; then
  echo "Compose API and Web did not become healthy" >&2
  exit 1
fi

metrics="$("${compose[@]}" exec -T api curl --fail --silent http://127.0.0.1:8080/metrics)"
grep -q '^mini_ai_ready 1$' <<<"$metrics"
page="$(curl --fail --silent "http://127.0.0.1:$port/")"
grep -q '<div id="root"></div>' <<<"$page"

E2E_WEB_BASE_URL="http://127.0.0.1:$port" \
E2E_API_BASE_URL="http://127.0.0.1:$port" \
E2E_SIM_CLUSTER=simulation \
  bash -c 'cd web && ./node_modules/.bin/playwright test --config playwright.config.ts tests/e2e/lifecycle.spec.ts'

echo "Clean Compose acceptance passed: PostgreSQL, API readiness and metrics, Web health and packaged SPA, and browser scheduler/task-query flows."
