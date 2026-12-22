# Docker Compose

This stack runs PostgreSQL, the Rust API, and the static Web UI. The Web container proxies `/api/` to the API, so the browser uses one origin.

Start the demo from the repository root.

```sh
cd deployment/docker
[ -f .env ] || cp compose.env.example .env
# Review the local-only password and port in .env.
docker compose --env-file .env config --quiet
docker compose --env-file .env up --build
```

Open <http://127.0.0.1:8081>. The sample config creates a `simulation` cluster in PostgreSQL's existing `public` schema with `node-a` (4 GPUs) and `node-b` (2 GPUs). The database data is stored in the named `postgres-data` volume.

Change the [policy settings](../../docs/scheduling-policies.md) in `deployment/docker/.env` and run `docker compose --env-file .env up -d` in that directory to recreate the API. Keep `DB_SCHEMA` and the configured simulation schemas in sync with the database. Initial nodes only seed a new inventory.

Stop the stack from the same directory with `docker compose --env-file .env down`. Use `down -v` only when you intentionally want to delete the local database volume and its data.

Optional settings such as Keycloak and real Kubernetes cluster credentials can be added to the `api` service environment. Keep secrets in an untracked `.env` file or a secret manager. This Compose setup is for local development and is not a highly available production database configuration.

## Browser acceptance against the packaged Web UI

Use a fresh, disposable stack with the default policy and the initially selected `simulation` cluster. The test submits, completes and cancels tasks. It expects an empty task list and leaves three records. Keep production and shared development databases separate.

Run from the repository root after the demo is ready. The test talks to the built Web UI and the API through the same Nginx port. If you changed the port or the initially selected cluster, set the matching URL and `E2E_SIM_CLUSTER`.

```sh
cd web
npm ci
npx --no-install playwright install chromium
export E2E_WEB_BASE_URL=http://127.0.0.1:8081
export E2E_API_BASE_URL="$E2E_WEB_BASE_URL/api/v1"
export E2E_SIM_CLUSTER=simulation
npx --no-install playwright test tests/e2e/lifecycle.spec.ts
```

For the policy comparison, start a separate empty stack with `SCHEDULER_PLACEMENT_STRATEGY=first_fit`, `SCHEDULER_QUEUE_POLICY=strict_fifo`, `WEB_REFRESH_INTERVAL_MS=150`, and `SIM_GPU_RESOURCE=vendor.test/accel`. Use the new stack's URL and cluster ID, then run `npx --no-install playwright test tests/e2e/policies.spec.ts` from `web/`. This scenario leaves three running tasks. Neither test needs the optional legacy API.

To run both scenarios with automatically isolated PostgreSQL schemas and the Vite proxy, follow [the workspace test instructions](../../README.md#运行验收).
