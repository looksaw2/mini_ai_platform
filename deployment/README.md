# Deployment

This directory contains container and Kubernetes deployment files for the API and Web UI.

- [`docker/`](docker/) builds both images and runs PostgreSQL, API, and Web UI with Docker Compose.
- [`kubernetes/`](kubernetes/) deploys two API and two Web replicas behind an Ingress. It expects a separately managed PostgreSQL database and a pre-created schema.

The manifests do not include Keycloak or production database infrastructure. Configure OIDC and Kubernetes cluster credentials through ConfigMaps and Secrets as described in the Kubernetes guide. Never commit populated `.env` files or Kubernetes Secrets.

See [Docker Compose instructions](docker/README.md) and [Kubernetes instructions](kubernetes/README.md).
