#!/usr/bin/env bash
# Claude Code hook at the start of a session (.claude/settings.json). If the checkout already has
# uncommitted changes, Claude learns about them, so it keeps its own work apart from them and doesn't
# throw them away. What this prints goes into Claude's context.

set -uo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
input=$(cat)
if command -v jq >/dev/null 2>&1; then
    source=$(jq -r '.source // "startup"' <<<"$input")
    [ "$source" = startup ] || exit 0
fi

changes=$(git -C "$root" status --porcelain 2>/dev/null | head -n 20)
[ -n "$changes" ] || exit 0

cat <<EOF
The checkout already had uncommitted changes when this session started:
$changes
They may not be yours. Don't reset, overwrite or commit them as part of your work. If your task
touches these files, ask the user first whether to commit them, so your changes stay separate.
EOF
