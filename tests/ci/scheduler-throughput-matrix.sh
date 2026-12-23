#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${TEST_DATABASE_URL:?Set a disposable PostgreSQL test database}"
export TEST_BIND_ADDR="${TEST_BIND_ADDR:-127.0.0.1:0}"
clients="${SCHEDULER_BENCH_CONCURRENCY:-64}"
operations="${SCHEDULER_BENCH_OPERATIONS_PER_CLIENT:-10}"
nodes="${SCHEDULER_BENCH_NODE_COUNT:-64}"
output="${SCHEDULER_THROUGHPUT_OUTPUT:-$(pwd)/tests/results/scheduler-throughput-$(date -u +%Y-%m-%d).txt}"
temporary="$(mktemp)"
trap 'unlink "$temporary"' EXIT
mkdir -p "$(dirname "$output")"
{
  printf 'run_at_utc=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  printf 'rustc=%s\n' "$(rustc +stable --version)"
  printf 'kernel=%s\n' "$(uname -srvo)"
  printf 'cpu_model=%s\n' "$(awk -F ': ' '/^model name/ {print $2; exit}' /proc/cpuinfo)"
  printf 'available_parallelism=%s\n' "$(getconf _NPROCESSORS_ONLN)"
  printf 'clients=%s operations_per_client=%s node_count=%s\n' "$clients" "$operations" "$nodes"
} > "$output"

for strategy in global node gpu; do
  if ! SCHEDULER_CONCURRENCY_STRATEGY="$strategy" \
      SCHEDULER_BENCH_CONCURRENCY="$clients" \
      SCHEDULER_BENCH_OPERATIONS_PER_CLIENT="$operations" \
      SCHEDULER_BENCH_NODE_COUNT="$nodes" \
      cargo +stable test --locked -p mini_ai_platform --test scheduler_benchmark \
        scheduler_submit_complete_throughput -- --ignored --exact --nocapture > "$temporary" 2>&1; then
    cat "$temporary"
    exit 1
  fi
  grep '^scheduler_benchmark strategy=' "$temporary" >> "$output"
done

cat "$output"
