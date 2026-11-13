#!/usr/bin/env bash
# Entfernt den Übungs-Cluster wieder vollständig.
set -euo pipefail
cd "$(dirname "$0")/.."
.dev/bin/kind delete cluster --name ocdeck-dev --kubeconfig .dev/kubeconfig
