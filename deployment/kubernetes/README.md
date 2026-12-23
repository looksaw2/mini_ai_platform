# Kubernetes deployment

The manifests deploy the API and Web UI. PostgreSQL is external: use a managed PostgreSQL service or an independently operated database, create a schema, and grant the application role schema usage and migration privileges before starting the API. The application runs migrations at startup.

## Build and load images

For a local `kind` cluster, run from the repository root:

```sh
docker build -f deployment/docker/Dockerfile.api -t mini-ai-platform-api:local .
docker build -f deployment/docker/Dockerfile.web -t mini-ai-platform-web:local .
kind load docker-image mini-ai-platform-api:local mini-ai-platform-web:local --name YOUR_KIND_CLUSTER
```

For a remote cluster, push these images to a registry it can access and update the image names in `api.yaml` and `web.yaml`.

## Configure database credentials and apply

The default simulation uses schema `mini_ai`. As a database administrator, create the schema for the application role (or grant that role `USAGE` and `CREATE` on the schema):

```sql
CREATE SCHEMA mini_ai AUTHORIZATION mini_ai_user;
```

Then provide the complete connection URL without putting it in a manifest:

```sh
export DATABASE_URL='postgresql://mini_ai_user:URL_ENCODED_PASSWORD@db.example.test:5432/mini_ai'
deployment/kubernetes/create-secret.sh
kubectl apply -k deployment/kubernetes
```

The script creates or updates the `mini-ai-platform-secrets` Secret. It also copies optional `OIDC_CLIENT_SECRET`, `RESEARCH_K8S_TOKEN`, and `RESEARCH_K8S_CA` environment variables when set. Do not put real values in ConfigMaps or commit populated Secrets.

To enable Keycloak, set `APP_PUBLIC_URL`, `OIDC_ISSUER_URL`, `OIDC_CLIENT_ID`, and `OIDC_ADMIN_GROUP` in `configmap.yaml`; provide `OIDC_CLIENT_SECRET` to the secret script. `APP_PUBLIC_URL` must match the externally reachable HTTPS origin. Configure TLS on the Ingress controller and add the matching host and TLS secret to `ingress.yaml` before exposing SSO, for example:

```yaml
tls:
  - hosts:
      - gpu.example.test
    secretName: mini-ai-platform-tls
```

To configure real Kubernetes clusters, add `KUBE_CLUSTERS_JSON` to `configmap.yaml`. Set each entry's `token_env` (and optional `ca_pem_env`) to an environment name such as `RESEARCH_K8S_TOKEN`; the API Deployment already maps the example names from the Secret. Add matching mappings for any additional environment names.

For a cluster using the `GpuWorkload` controller, set that entry's `gpu_workload_controller` to `true`, build and publish `mini-ai-platform-controller`, and install `deployment/kubernetes/crd/gpuworkload.yaml` plus the controller Role/Deployment in the target workload namespace. The controller's in-cluster ServiceAccount is deliberately namespace-scoped. Install one controller in each target cluster where this mode is enabled; the API talks to that cluster through its configured token, while the controller watches its local cluster using its ServiceAccount. Build locally with `docker build -f deployment/docker/Dockerfile.controller -t mini-ai-platform-controller:local .`; load the image into kind alongside the API and Web images.

## Access and operations

The sample Ingress uses class `nginx` and host `gpu.example.test`. Install/configure an Ingress controller, change the hostname, and point DNS at the controller. Without Ingress, use port forwarding:

```sh
kubectl -n mini-ai-platform port-forward service/web 8081:8080
```

Then open <http://127.0.0.1:8081>. The Web container proxies API requests to the in-cluster `api` Service. The API Deployment has two replicas and defaults to the `node` scheduler strategy; configure a shared PostgreSQL database for every replica.

Inspect rollout and logs with:

```sh
kubectl -n mini-ai-platform rollout status deployment/mini-ai-platform-api
kubectl -n mini-ai-platform rollout status deployment/mini-ai-platform-web
kubectl -n mini-ai-platform logs deployment/mini-ai-platform-api
```
