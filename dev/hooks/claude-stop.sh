#!/usr/bin/env bash
# Claude Code hook when Claude wants to finish (.claude/settings.json). Runs `dev/check.sh fast` on
# the changes. If a check fails, exit code 2 sends the output back to Claude, which keeps working.
#
# The rounds are capped. After MAX failed rounds in a session, Claude gets one more turn to tell the
# user what still fails, and then it may stop. A session that can't fix a check must not loop forever.
# The state lives in the Git folder of the checkout, under ocdeck-check/.

set -uo pipefail

MAX=3

root=$(cd "$(dirname "$0")/../.." && pwd)
input=$(cat)
session=unknown
if command -v jq >/dev/null 2>&1; then
    session=$(jq -r '.session_id // "unknown"' <<<"$input" | tr -c 'A-Za-z0-9_-' '_')
fi

git_dir=$(git -C "$root" rev-parse --absolute-git-dir 2>/dev/null) || exit 0
state="$git_dir/ocdeck-check"
mkdir -p "$state"

# What the commits and files look like right now. If nothing changed since the last run, its result
# still holds.
fingerprint() {
    git -C "$root" rev-parse HEAD
    git -C "$root" diff HEAD
    git -C "$root" ls-files --others --exclude-standard -z |
        while IFS= read -r -d '' f; do cksum "$root/$f" 2>/dev/null; done
}
now=$(fingerprint | cksum)

if [ "$(cat "$state/last-pass" 2>/dev/null)" = "$now" ]; then
    exit 0
fi

rounds_file="$state/rounds-$session"
rounds=$(cat "$rounds_file" 2>/dev/null || echo 0)
if [ "$rounds" -gt "$MAX" ]; then
    exit 0
fi

if [ "$(cat "$state/last-fail" 2>/dev/null)" = "$now" ] && [ -f "$state/last-fail.log" ]; then
    out=$(cat "$state/last-fail.log")
    rc=1
else
    out=$("$root/dev/check.sh" fast 2>&1)
    rc=$?
fi

if [ $rc = 0 ]; then
    printf '%s\n' "$now" >"$state/last-pass"
    rm -f "$rounds_file" "$state/last-fail" "$state/last-fail.log"
    exit 0
fi

printf '%s\n' "$now" >"$state/last-fail"
printf '%s\n' "$out" >"$state/last-fail.log"
rounds=$((rounds + 1))
printf '%s\n' "$rounds" >"$rounds_file"

# Keep the message short enough to read. The full logs are in target/check-logs/.
out=$(printf '%s\n' "$out" | tail -n 150)

if [ "$rounds" -le "$MAX" ]; then
    cat >&2 <<EOF
dev/check.sh fast failed (round $rounds of $MAX). Fix the cause in the code or the tests and finish
again. The checks and their settings stay as they are (AGENTS.md, "Checks").

$out
EOF
else
    cat >&2 <<EOF
dev/check.sh fast still fails after $MAX rounds. Stop here and tell the user which checks fail,
what you tried and what you think the cause is.

$out
EOF
fi
exit 2
