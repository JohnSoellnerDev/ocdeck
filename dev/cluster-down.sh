#!/usr/bin/env bash
# Removes the practice cluster completely.
set -euo pipefail
cd "$(dirname "$0")/.."
.dev/bin/kind delete cluster --name ocdeck-dev --kubeconfig .dev/kubeconfig
