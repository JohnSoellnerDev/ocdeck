#!/usr/bin/env bash
# Legt einen kleinen Übungs-Cluster (kind in Docker) an und spielt die Demo-Workloads ein.
# Alles landet unter .dev/ im Projekt; ~/.kube/config wird nicht angefasst.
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
  # Gibt es schon, ist aber vielleicht mit dev/cluster-stop.sh angehalten worden.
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
# Nach einem Neustart des Clusters melden die Deployments kurz noch den alten Stand; deshalb auf die Pods selbst warten.
# Auch die Pods tragen anfangs noch ihren Zustand von vor dem Anhalten, bis das Kubelet sie neu gemeldet hat:
# Ohne die Pause wäre das Warten sofort erfüllt.
sleep 5
"$BIN/oc" -n payments-dev wait --for=condition=Ready pod -l 'app in (payment-api,ledger-service,redis)' --timeout=180s
for d in toolbox runner cache gateway; do
  "$BIN/oc" -n payments-ext rollout status "deploy/$d" --timeout=240s
done
# Das JDK-Image ist groß; beim ersten Mal dauert das Laden.
for d in orders-api shipping-api; do
  "$BIN/oc" -n orders-dev rollout status "deploy/$d" --timeout=600s
done
"$BIN/oc" get pods -A --field-selector metadata.namespace!=kube-system
echo "Fertig. KUBECONFIG=$KUBECONFIG"
