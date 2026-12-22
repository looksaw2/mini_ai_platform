#!/usr/bin/env bash
set -euo pipefail

: "${DATABASE_URL:?Set DATABASE_URL to the PostgreSQL connection URL}"

kubectl apply -f "$(dirname "$0")/namespace.yaml"

secret_args=(--from-literal="DATABASE_URL=${DATABASE_URL}")
for name in OIDC_CLIENT_SECRET RESEARCH_K8S_TOKEN RESEARCH_K8S_CA; do
    if [[ -n "${!name:-}" ]]; then
        secret_args+=(--from-literal="${name}=${!name}")
    fi
done

kubectl -n mini-ai-platform create secret generic mini-ai-platform-secrets \
    "${secret_args[@]}" \
    --dry-run=client \
    -o yaml | kubectl apply -f -
