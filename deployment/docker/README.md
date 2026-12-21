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
