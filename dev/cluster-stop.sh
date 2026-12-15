#!/usr/bin/env bash
# Stops the practice cluster without deleting it. dev/cluster-up.sh starts it again.
set -euo pipefail
docker stop ocdeck-dev-control-plane >/dev/null
echo "Practice cluster stopped."
