#!/usr/bin/env bash
set -euo pipefail
: "${KUBECONFIG:?Set an explicit kubeconfig for the isolated kind cluster}"
bundle="$(mktemp -d)"
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$bundle"' EXIT
version=2.8.10
registry=cr.chaos-mesh.dev/chaos-mesh
images=("$registry/chaos-mesh:v$version" "$registry/chaos-daemon:v$version" "$registry/chaos-coredns:v0.2.8")
for image in "${images[@]}"; do
  docker image inspect "$image" >/dev/null 2>&1 || docker pull --platform linux/amd64 "$image"
done
docker save --platform linux/amd64 -o "$bundle/images.tar" "${images[@]}"
context="$(kubectl config current-context)"
for node in "$(kubectl --context "$context" get node -l chaos-gpu-node=node-a -o jsonpath='{.items[0].metadata.name}')" \
            "$(kubectl --context "$context" get node -l chaos-gpu-node=node-b -o jsonpath='{.items[0].metadata.name}')"; do
  docker exec --privileged -i "$node" ctr --namespace=k8s.io images import --platform linux/amd64 - < "$bundle/images.tar"
done
curl -fsSL --retry 2 "https://charts.chaos-mesh.org/chaos-mesh-$version.tgz" -o "$bundle/chart.tgz"
helm --kube-context "$context" upgrade --install chaos-mesh "$bundle/chart.tgz" \
  --namespace chaos-mesh --create-namespace --wait --timeout 3m \
  --set chaosDaemon.runtime=containerd --set chaosDaemon.socketPath=/run/containerd/containerd.sock \
  --set controllerManager.replicaCount=1 --set controllerManager.nodeSelector.chaos-gpu-node=node-b \
  --set controllerManager.imagePullPolicy=Never --set chaosDaemon.imagePullPolicy=Never \
  --set dnsServer.imagePullPolicy=Never --set dashboard.create=false
