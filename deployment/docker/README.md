# Docker Compose

This stack runs PostgreSQL, the Rust API, and the static Web UI. The Web container proxies `/api/` to the API, so the browser uses one origin.

From the repository root:

```sh
cp deployment/docker/compose.env.example .env
# Review the local-only password and port in .env.
docker compose -f deployment/docker/compose.yaml config
docker compose -f deployment/docker/compose.yaml up --build
```

Open <http://127.0.0.1:8081>. The sample config creates a `simulation` cluster in PostgreSQL's existing `public` schema with `node-a` (4 GPUs) and `node-b` (2 GPUs). The database data is stored in the named `postgres-data` volume.

Stop the stack with `docker compose -f deployment/docker/compose.yaml down`. Use `down -v` only when you intentionally want to delete the local database volume and its data.

Optional settings such as Keycloak and real Kubernetes cluster credentials can be added to the `api` service environment. Keep secrets in an untracked `.env` file or a secret manager. This Compose setup is for local development and is not a highly available production database configuration.
