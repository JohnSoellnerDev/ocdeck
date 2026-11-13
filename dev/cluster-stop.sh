#!/usr/bin/env bash
# Hält den Übungs-Cluster an, ohne ihn zu löschen. dev/cluster-up.sh startet ihn wieder.
set -euo pipefail
docker stop ocdeck-dev-control-plane >/dev/null
echo "Übungs-Cluster angehalten."
