#!/usr/bin/env bash
# Claude Code hook after Edit and Write (.claude/settings.json). Formats the file and checks it for
# secrets and the project rules with `dev/check.sh quick --fix`. Exit code 2 shows the problems to
# Claude, which then fixes them.

set -uo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
input=$(cat)
command -v jq >/dev/null 2>&1 || exit 0

file=$(jq -r '.tool_input.file_path // empty' <<<"$input")
case "$file" in
    "$root"/*) ;;
    *) exit 0 ;;
esac
[ -f "$file" ] || exit 0

if ! out=$("$root/dev/check.sh" quick --fix "$file" 2>&1); then
    printf 'dev/check.sh found problems in %s:\n%s\n' "${file#"$root"/}" "$out" >&2
    exit 2
fi
exit 0
