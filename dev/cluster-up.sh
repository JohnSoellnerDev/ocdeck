#!/usr/bin/env bash
# Creates a small practice cluster (kind in Docker) and applies the demo workloads.
# Everything goes into .dev/ in the project. ~/.kube/config is not touched.
set -euo pipefail
cd "$(dirname "$0")/.."
DEV="$PWD/.dev"; BIN="$DEV/bin"; mkdir -p "$BIN"
export KUBECONFIG="$DEV/kubeconfig"
if [ ! -x "$BIN/kind" ]; then
  curl -fsSL -o "$BIN/kind" https://github.com/kubernetes-sigs/kind/releases/latest/download/kind-linux-amd64
  chmod +x "$BIN/kind"
fi
if [ ! -x "$BIN/oc" ]; then
  curl -fsSL https://mirror.openshift.com/pub/openshift-v4/clients/ocp/stable/openshift-client-linux.tar.gz | tar -xz -C "$BIN" oc
fi
if "$BIN/kind" get clusters 2>/dev/null | grep -qx ocdeck-dev; then
  # Exists already, but may have been stopped with dev/cluster-stop.sh.
  docker start ocdeck-dev-control-plane >/dev/null
else
  "$BIN/kind" create cluster --name ocdeck-dev --kubeconfig "$KUBECONFIG" --wait 120s
fi
for _ in $(seq 1 60); do
  "$BIN/oc" get --raw=/readyz >/dev/null 2>&1 && break
  sleep 2
done
"$BIN/oc" apply -f dev/demo.yaml -f dev/orders.yaml
for w in deploy/payment-api sts/redis deploy/report-service; do
  "$BIN/oc" -n payments-dev rollout status "$w" --timeout=180s
done
# After a cluster restart the deployments report their old state for a short while, so wait for the pods themselves.
# The pods also keep their state from before the stop until the kubelet has reported them again.
# Without the pause the wait would be satisfied at once.
sleep 5
"$BIN/oc" -n payments-dev wait --for=condition=Ready pod -l 'app in (payment-api,ledger-service,redis)' --timeout=180s
for d in toolbox runner cache gateway; do
  "$BIN/oc" -n payments-ext rollout status "deploy/$d" --timeout=240s
done
# The JDK image is large. Pulling it takes a while the first time.
for d in orders-api shipping-api; do
  "$BIN/oc" -n orders-dev rollout status "deploy/$d" --timeout=600s
done
"$BIN/oc" get pods -A --field-selector metadata.namespace!=kube-system
echo "Done. KUBECONFIG=$KUBECONFIG"
