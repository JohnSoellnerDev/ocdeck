#!/usr/bin/env bash
# All checks for ocdeck in one place. Claude Code hooks, Git hooks and CI run this script, so a change
# that passes here passes CI as well. CONTRIBUTING.md says when each stage runs.
#
# Stages:
#   dev/check.sh quick [--fix] [FILE...]   Formatting, secrets and project rules for single files.
#                                         Without FILE it checks the staged files (pre-commit).
#                                         With --fix it formats the files instead of only checking.
#   dev/check.sh fast                     Before you finish. Lints, tests and the checks that fit
#                                         what changed compared to main.
#   dev/check.sh full                     All steps CI runs on a push, with mutants and a short fuzz run.
#   dev/check.sh deep                     Every mutant, long fuzz runs and many property cases. Takes hours.
#
# Single steps run by name, for example `dev/check.sh clippy test`. `dev/check.sh help` lists them.
#
# Settings:
#   git config ocdeck.runner CMD       Runs the heavy steps through CMD, a shell command that gets the
#                                      command line to run as $1. Use it to run them on another machine.
#   git config ocdeck.authorEmail ADDR The only author address allowed in new commits.
#   OCDECK_JOBS                        The most build and test threads.
#   OCDECK_BASE                        The commit to compare with. The default is the merge base with main.
#   OCDECK_FUZZ_SECONDS                Seconds per fuzz target (60, or 1200 in deep).
#   OCDECK_PROPTEST_CASES              Cases per property in the proptests step (20000).
#   OCDECK_MUTANTS_SHARD               k/n, so mutants-all tests only one part of the mutants.

set -uo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root" || exit 1

if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
fi
if [ -n "${OCDECK_JOBS:-}" ]; then
    export CARGO_BUILD_JOBS="$OCDECK_JOBS" RUST_TEST_THREADS="$OCDECK_JOBS"
fi

# A step returns this when it can't run here because a tool is missing.
SKIP=75
LOCAL_STEPS="rules shell secrets secrets-all java review"
HEAVY_STEPS="fmt clippy clippy-app test deny advisories advisories-all ui mutants mutants-all fuzz proptests"
GITLEAKS_HINT="Get it from https://github.com/gitleaks/gitleaks/releases."
DASH=$(printf '\342\200\224')

logs="$root/target/check-logs"
passed=0
failed=""
skipped=""

say() { printf '%s\n' "$*"; }
in_ci() { [ -n "${CI:-}" ]; }
in_actions() { [ "${GITHUB_ACTIONS:-}" = true ]; }

# Reports a problem. GitHub Actions shows it as an annotation.
problem() {
    if in_actions; then say "::error::$*"; else say "$*"; fi
}

# Checks that a program is there. Without it the step is skipped, except in CI.
need() {
    command -v "$1" >/dev/null 2>&1 && return 0
    if in_ci; then
        problem "$1 is missing. $2"
        return 1
    fi
    say "$1 is not installed. $2"
    return $SKIP
}

# Like `need`, for a cargo subcommand such as `deny`, or `+nightly fuzz`.
need_cargo() {
    # shellcheck disable=SC2086
    cargo $1 --version >/dev/null 2>&1 && return 0
    if in_ci; then
        problem "cargo $1 is missing. $2"
        return 1
    fi
    say "cargo $1 is not installed. $2"
    return $SKIP
}

# The commit the changes are compared with.
base_commit() {
    if [ -n "${OCDECK_BASE:-}" ]; then
        git rev-parse "$OCDECK_BASE"
        return
    fi
    local ref
    for ref in origin/main main; do
        if git rev-parse -q --verify "$ref^{commit}" >/dev/null; then
            git merge-base HEAD "$ref" && return
        fi
    done
    git rev-parse HEAD
}

# Files that differ from the base commit, committed or not, and new files.
changed_files() {
    { git diff --name-only "$BASE"; git ls-files --others --exclude-standard; } | LC_ALL=C sort -u
}

untracked_files() {
    git ls-files --others --exclude-standard
}

# Runs one step. Locally its output goes to a log file and shows only when the step fails. In CI it
# shows in full.
run() {
    local name=$1 fn rc start=$SECONDS
    fn="step_$(printf '%s' "$name" | tr '-' '_')"
    if in_ci; then
        in_actions && say "::group::$name"
        "$fn"
        rc=$?
        in_actions && say "::endgroup::"
    else
        mkdir -p "$logs"
        "$fn" >"$logs/$name.log" 2>&1
        rc=$?
    fi
    case $rc in
        0)
            passed=$((passed + 1))
            say "ok    $name ($((SECONDS - start))s)"
            ;;
        "$SKIP")
            skipped="$skipped $name"
            say "skip  $name: $(tail -n 1 "$logs/$name.log" 2>/dev/null)"
            ;;
        *)
            failed="$failed $name"
            say "FAIL  $name ($((SECONDS - start))s)"
            if ! in_ci; then
                tail -n 60 "$logs/$name.log" | sed 's/^/      /'
                say "      Full log: target/check-logs/$name.log"
            fi
            ;;
    esac
}

is_heavy() {
    case " $HEAVY_STEPS " in *" $1 "*) return 0 ;; esac
    return 1
}

# Runs steps here, or the heavy ones through the runner from `git config ocdeck.runner`.
run_steps() {
    local runner step here="" there=""
    for step; do
        if is_heavy "$step"; then there="$there $step"; else here="$here $step"; fi
    done
    for step in $here; do run "$step"; done
    [ -n "$there" ] || return 0

    runner=$(git config --get ocdeck.runner 2>/dev/null || true)
    if [ -z "$runner" ] || [ -n "${OCDECK_IN_RUNNER:-}" ] || in_ci; then
        for step in $there; do run "$step"; done
        return 0
    fi

    local cmd var out
    cmd="OCDECK_IN_RUNNER=1 OCDECK_BASE=$BASE"
    for var in OCDECK_JOBS OCDECK_FUZZ_SECONDS OCDECK_PROPTEST_CASES OCDECK_MUTANTS_SHARD; do
        eval "[ -n \"\${$var:-}\" ] && cmd=\"\$cmd $var=\$(printf %q \"\$$var\")\""
    done
    cmd="$cmd dev/check.sh$there"
    say "Running$there through the runner (git config ocdeck.runner)."
    mkdir -p "$logs"
    out="$logs/runner.log"
    bash -c "$runner" ocdeck-runner "$cmd" 2>&1 | tee "$out" | grep -E '^(ok|skip|FAIL) |^      '
    local result
    result=$(grep '^check-result: ' "$out" | tail -n 1)
    case "$result" in
        "check-result: ok")
            passed=$((passed + $(grep -c '^ok ' "$out")))
            ;;
        "check-result: failed="*)
            failed="$failed ${result#check-result: failed=}"
            ;;
        *)
            failed="$failed runner"
            say "FAIL  runner: no result. Last lines:"
            tail -n 30 "$out" | sed 's/^/      /'
            ;;
    esac
    local s
    for s in $(grep '^skip ' "$out" | sed 's/^skip  \([^:]*\):.*/\1/'); do skipped="$skipped $s"; done
}

finish() {
    say ""
    if [ -n "$skipped" ]; then
        say "Skipped:$skipped. Install the missing tools to run them here. CI runs them."
    fi
    if [ -n "$failed" ]; then
        say "Failed:$failed"
        say "check-result: failed=${failed# }"
        exit 1
    fi
    say "Passed $passed steps."
    say "check-result: ok"
    exit 0
}

# --- Project rules ---------------------------------------------------------------------------------

# Rules for text files. Reads paths, prints problems, fails if there are any.
check_text() {
    local f bad=0 port_word
    port_word='(busy[[:space:]]+ports?|ports?[[:space:]]+((is|are)[[:space:]]+)?busy)([^[:alnum:]_]|$)'
    while IFS= read -r f; do
        [ -f "$f" ] || continue
        case "$f" in
            ui/dist/* | *.lock | *package-lock.json | *.class | *.png | *.ico | *.jar) continue ;;
        esac
        grep -Iq . "$f" 2>/dev/null || continue
        if grep -n -F "$DASH" "$f" | sed "s|^|$f:|; s|$|  <- Write a comma, a period or parentheses instead of an em dash.|" | grep .; then
            bad=1
        fi
        if grep -n -i -E "(^|[^[:alnum:]_])$port_word" "$f" | sed "s|^|$f:|; s|$|  <- Say \"in use\" for a port that something else holds.|" | grep .; then
            bad=1
        fi
        if grep -n -E '^(<<<<<<<|>>>>>>>)( |$)' "$f" | sed "s|^|$f:|; s|$|  <- Merge conflict marker.|" | grep .; then
            bad=1
        fi
    done
    return $bad
}

# Rust tests sit next to their module in a file named after it, like src/oc.tests.rs for src/oc.rs.
check_test_files() {
    if git ls-files -co --exclude-standard -- '*.rs' | grep -E '(^|/)(tests|proptests)\.rs$' | sed "s|$|  <- Name the test file after its module, like oc.tests.rs next to oc.rs (see AGENTS.md).|" | grep .; then
        return 1
    fi
}

# Rules for lines that the changes add. Tests must not be switched off quietly, and Rust tests sit in
# their own files.
check_added_lines() {
    local f added bad=0
    for f in $(changed_files); do
        [ -f "$f" ] || continue
        case "$f" in *.rs | *.ts | *.js | *.cjs | *.svelte) ;; *) continue ;; esac
        if git ls-files --error-unmatch "$f" >/dev/null 2>&1; then
            added=$(git diff -U0 "$BASE" -- "$f" | grep '^+' | grep -v '^+++ ')
        else
            added=$(sed 's/^/+/' "$f")
        fi
        if printf '%s\n' "$added" | grep -E '#\[ignore' | sed "s|^+|$f: |; s|$|  <- Don't ignore tests. Fix the test, or ask before you remove it.|" | grep .; then
            bad=1
        fi
        if printf '%s\n' "$added" | grep -E '(^|[^[:alnum:]_])(it|test|describe)\.(skip|only)\(' | sed "s|^+|$f: |; s|$|  <- Don't skip tests or run only some of them.|" | grep .; then
            bad=1
        fi
        if [ "${f%.rs}" != "$f" ] && printf '%s\n' "$added" | grep -E '^\+[[:space:]]*(pub(\([a-z]+\))? )?mod (tests|proptests)[[:space:]]*\{' | sed "s|^+|$f: |; s|$|  <- Put the tests in their own file, like oc.tests.rs next to oc.rs (see AGENTS.md).|" | grep .; then
            bad=1
        fi
    done
    return $bad
}

# The first line of a commit message must follow Conventional Commits.
conventional() {
    grep -q -E '^((feat|fix|refactor|docs|test|ci|chore|perf|build|style|revert)(\([^()]+\))?!?: [^[:space:]]|Merge |Revert "|(fixup|squash|amend)! )' <<<"$1"
}

check_message() {
    local subject=$1 body=$2 where=$3 bad=0
    if ! conventional "$subject"; then
        say "$where: \"$subject\"  <- Start with a Conventional Commits type, like \"fix: ...\" or \"docs(cli): ...\"."
        bad=1
    fi
    if grep -q -F "$DASH" <<<"$body"; then
        say "$where: The message has an em dash. Write a comma, a period or parentheses instead."
        bad=1
    fi
    return $bad
}

check_author() {
    local email=$1 where=$2 wanted
    wanted=$(git config --get ocdeck.authorEmail 2>/dev/null || true)
    [ -z "$wanted" ] && return 0
    if [ "$(printf '%s' "$email" | tr '[:upper:]' '[:lower:]')" != "$(printf '%s' "$wanted" | tr '[:upper:]' '[:lower:]')" ]; then
        say "$where: The author is $email, but ocdeck.authorEmail wants $wanted."
        return 1
    fi
}

check_commits() {
    local head bad=0 hash email subject
    head=$(git rev-parse HEAD)
    [ "$BASE" = "$head" ] && return 0
    while IFS="$(printf '\t')" read -r hash email subject; do
        [ -n "$hash" ] || continue
        check_message "$subject" "$(git log -1 --format=%B "$hash")" "commit $(git rev-parse --short "$hash")" || bad=1
        check_author "$email" "commit $(git rev-parse --short "$hash")" || bad=1
    done <<EOF
$(git log --no-merges --format='%H%x09%ae%x09%s' "$BASE..HEAD")
EOF
    return $bad
}

# --- Steps -----------------------------------------------------------------------------------------

step_rules() {
    local bad=0
    git ls-files -co --exclude-standard | check_text || bad=1
    check_added_lines || bad=1
    check_test_files || bad=1
    check_commits || bad=1
    [ $bad = 0 ] && say "The text, the files, the new lines and the commit messages follow the rules."
    return $bad
}

# The shell scripts of the checks and hooks.
step_shell() {
    need shellcheck "Get it from https://github.com/koalaman/shellcheck/releases." || return
    shellcheck -S warning dev/check.sh dev/hooks/*.sh .githooks/*
}

gitleaks_args() {
    printf '%s\n' --no-banner --no-color --redact --verbose --log-level warn --config "$root/.gitleaks.toml"
}

# Secrets in what changed compared to the base commit: new commits, changed and new files.
step_secrets() {
    need gitleaks "$GITLEAKS_HINT" || return
    local rc=0 f args
    args=$(gitleaks_args)
    # shellcheck disable=SC2086
    {
        if [ "$BASE" != "$(git rev-parse HEAD)" ]; then
            gitleaks git $args --log-opts="$BASE..HEAD" . || rc=1
        fi
        gitleaks git $args --pre-commit . || rc=1
        gitleaks git $args --pre-commit --staged . || rc=1
        for f in $(untracked_files); do
            gitleaks dir $args "$f" || rc=1
        done
    }
    return $rc
}

step_secrets_all() {
    need gitleaks "$GITLEAKS_HINT" || return
    # shellcheck disable=SC2046
    gitleaks git $(gitleaks_args) .
}

step_fmt() {
    cargo fmt --all -- --check
}

step_clippy() {
    cargo clippy --all-targets --locked -p ocdeck -- -D warnings
}

# The desktop app needs extra system libraries on Linux (WebKitGTK).
step_clippy_app() {
    cargo clippy --all-targets --locked -p ocdeck-app -- -D warnings
}

step_test() {
    cargo test --locked -p ocdeck
}

# The property tests with many more cases than in `test`.
step_proptests() {
    PROPTEST_CASES="${OCDECK_PROPTEST_CASES:-20000}" cargo test --locked -p ocdeck proptests::
}

step_deny() {
    need_cargo deny "Install it with 'cargo install --locked cargo-deny'." || return
    cargo deny --workspace check bans licenses sources
}

audit_cargo() {
    need_cargo deny "Install it with 'cargo install --locked cargo-deny'." || return
    cargo deny --workspace check advisories
}

audit_npm() {
    need npm "Install Node.js." || return
    (cd ui && npm audit --package-lock-only)
}

# Known vulnerabilities, for the lock files that changed. New advisories for unchanged dependencies
# come up in the weekly security workflow, so they don't block unrelated changes.
step_advisories() {
    local rc=0 changed
    changed=$(changed_files)
    if grep -q -x 'Cargo.lock' <<<"$changed"; then
        audit_cargo || rc=$?
    else
        say "Cargo.lock is unchanged."
    fi
    if grep -q -x 'ui/package-lock.json' <<<"$changed"; then
        audit_npm || rc=$?
    else
        say "ui/package-lock.json is unchanged."
    fi
    return $rc
}

step_advisories_all() {
    local rc=0
    audit_cargo || rc=$?
    audit_npm || rc=$?
    return $rc
}

dist_state() {
    (cd ui/dist 2>/dev/null && find . -type f -exec cksum {} \; | LC_ALL=C sort)
}

# The UI checks and tests, and whether ui/dist is the build of ui/ (the program embeds ui/dist).
step_ui() {
    need npm "Install Node.js." || return
    (
        cd ui || exit 1
        if [ ! -f node_modules/.package-lock.json ] || [ package-lock.json -nt node_modules/.package-lock.json ]; then
            npm ci || exit 1
        fi
        npm run check && npm test
    ) || return 1
    local before after
    before=$(dist_state)
    (cd ui && npm run build) || return 1
    after=$(dist_state)
    if [ "$before" != "$after" ]; then
        git status --short -- ui/dist
        problem "ui/dist does not match the source under ui/. The build has updated it. Commit ui/dist with the change."
        return 1
    fi
}

# The relay and the agent are committed as classes, so ocdeck builds without a JDK. They must match
# their source byte for byte, which needs the same JDK as CI.
step_java() {
    need javac "Install JDK 21." || return
    local major tmp rc=0 f name
    major=$(javac -version 2>&1 | sed -n 's/^javac \([0-9]*\).*/\1/p')
    if [ "$major" != 21 ]; then
        if in_ci; then
            problem "The classes need JDK 21, found javac $major."
            return 1
        fi
        say "Found javac $major. The classes only match with JDK 21."
        return $SKIP
    fi
    tmp=$(mktemp -d)
    javac --release 8 -Xlint:-options -d "$tmp/relay" relay/OcdeckRelay.java || rc=1
    if [ $rc = 0 ] && ! cmp -s "$tmp/relay/OcdeckRelay.class" relay/OcdeckRelay.class; then
        javap -c -p relay/OcdeckRelay.class >"$tmp/old.txt"
        javap -c -p "$tmp/relay/OcdeckRelay.class" >"$tmp/new.txt"
        diff "$tmp/old.txt" "$tmp/new.txt" | head -60
        problem "relay/OcdeckRelay.class does not match relay/OcdeckRelay.java. Run 'javac --release 8 -d relay relay/OcdeckRelay.java' and commit the class."
        rc=1
    fi
    javac --release 8 -Xlint:-options -d "$tmp/agent" agent/OcdeckHosts.java || rc=1
    javac --release 18 -cp "$tmp/agent" -d "$tmp/agent" agent/OcdeckResolver.java || rc=1
    for f in "$tmp"/agent/*.class; do
        name=$(basename "$f")
        if ! cmp -s "$f" "agent/$name"; then
            problem "agent/$name does not match the source. Run 'javac --release 8 -d agent agent/OcdeckHosts.java' and 'javac --release 18 -cp agent -d agent agent/OcdeckResolver.java' and commit the classes."
            rc=1
        fi
    done
    if [ "$(ls "$tmp"/agent/*.class | wc -l)" != "$(ls agent/*.class | wc -l)" ]; then
        problem "agent/ has a different number of classes than the build of its source."
        rc=1
    fi
    rm -rf "$tmp"
    [ $rc = 0 ] && say "The relay and agent classes match their source."
    return $rc
}

mutant_jobs() {
    local jobs=$((${OCDECK_JOBS:-4} / 4))
    [ $jobs -lt 1 ] && jobs=1
    printf '%s' "$jobs"
}

# Mutation tests for the lines that changed. Each mutant is a small change to the code, like `<` to
# `<=` or a function that returns a default value. A test must fail for every one of them.
step_mutants() {
    need_cargo mutants "Install it with 'cargo install --locked cargo-mutants'." || return
    local diff="$root/target/mutants.diff" f rc
    mkdir -p "$root/target"
    git diff "$BASE" -- '*.rs' >"$diff"
    for f in $(untracked_files); do
        case "$f" in *.rs) git diff --no-index -- /dev/null "$f" >>"$diff" ;; esac
    done
    if [ ! -s "$diff" ]; then
        say "No Rust changes compared to $(git rev-parse --short "$BASE")."
        return 0
    fi
    # Without debug information each mutant builds faster.
    CARGO_PROFILE_DEV_DEBUG=0 cargo mutants --no-shuffle --package ocdeck --in-diff "$diff" --output "$root/target/mutants-diff" --jobs "$(mutant_jobs)"
    rc=$?
    case $rc in
        0) return 0 ;;
        3)
            say "Some mutants made the tests hang until the timeout. That counts as caught."
            return 0
            ;;
        2)
            problem "No test fails for the mutants in target/mutants-diff/mutants.out/missed.txt. Add a test that fails for each of them."
            return 1
            ;;
        *) return 1 ;;
    esac
}

# All mutants. This reports the gaps and only fails if the run itself fails.
step_mutants_all() {
    need_cargo mutants "Install it with 'cargo install --locked cargo-mutants'." || return
    local rc shard=()
    [ -n "${OCDECK_MUTANTS_SHARD:-}" ] && shard=(--shard "$OCDECK_MUTANTS_SHARD")
    CARGO_PROFILE_DEV_DEBUG=0 cargo mutants --no-shuffle --package ocdeck --output "$root/target/mutants-all" --jobs "$(mutant_jobs)" ${shard[@]+"${shard[@]}"}
    rc=$?
    if [ -f target/mutants-all/mutants.out/missed.txt ]; then
        say "Missed mutants: $(wc -l <target/mutants-all/mutants.out/missed.txt). See target/mutants-all/mutants.out/missed.txt."
        if in_actions && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
            {
                say "### Missed mutants ${OCDECK_MUTANTS_SHARD:-}"
                say ""
                say "$(wc -l <target/mutants-all/mutants.out/missed.txt) mutants were missed. No test fails for them."
                say ""
                say '```'
                head -n 200 target/mutants-all/mutants.out/missed.txt
                say '```'
            } >>"$GITHUB_STEP_SUMMARY"
        fi
    fi
    case $rc in 0 | 2 | 3) return 0 ;; *) return 1 ;; esac
}

# Runs every fuzz target in fuzz/ for OCDECK_FUZZ_SECONDS. The corpus in fuzz/corpus/ grows with each
# run, and fuzz/seeds/ holds the committed starting inputs. The targets build with the same crate
# versions as the main workspace. Without a sanitizer they run several times faster, and the code
# has no `unsafe` that one could check.
step_fuzz() {
    need_cargo "+nightly fuzz" "Install it with 'rustup toolchain install nightly' and 'cargo install --locked cargo-fuzz'." || return
    local secs=${OCDECK_FUZZ_SECONDS:-60} src target rc=0 dirs
    cp Cargo.lock fuzz/Cargo.lock
    for src in fuzz/fuzz_targets/*.rs; do
        target=$(basename "$src" .rs)
        mkdir -p "fuzz/corpus/$target"
        dirs="$root/fuzz/corpus/$target"
        [ -d "fuzz/seeds/$target" ] && dirs="$dirs $root/fuzz/seeds/$target"
        say "Fuzzing $target for ${secs}s."
        # shellcheck disable=SC2086
        if ! cargo +nightly fuzz run --sanitizer none --debug-assertions "$target" $dirs -- -max_total_time="$secs" -timeout=10 -print_final_stats=1; then
            problem "The fuzz target $target found an input that breaks the code. It is in fuzz/artifacts/$target/. Copy it to fuzz/regressions/$target/, where cargo test runs it, and fix the code."
            rc=1
        fi
    done
    return $rc
}

# Lists changes to paths that need a careful human review (dev/review-paths.txt). Never fails.
step_review() {
    local f pattern hits=""
    for f in $(changed_files); do
        while IFS= read -r pattern; do
            case "$pattern" in '' | '#'*) continue ;; esac
            # shellcheck disable=SC2254
            case "$f" in $pattern)
                hits="$hits $f"
                break
                ;;
            esac
        done <dev/review-paths.txt
    done
    if [ -z "$hits" ]; then
        say "No changes to paths that need a careful review."
        return 0
    fi
    say "These changes need a careful human review (dev/review-paths.txt):"
    for f in $hits; do
        say "  $f"
        in_actions && say "::notice file=$f::This file is on the list of paths that need a careful human review."
    done
    if in_actions && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        {
            say "### Paths that need a careful review"
            say ""
            for f in $hits; do say "- \`$f\`"; done
        } >>"$GITHUB_STEP_SUMMARY"
    fi
    return 0
}

# --- Stages ----------------------------------------------------------------------------------------

stage_quick() {
    local fix=0 staged=0 f bad=0 rs="" edition
    if [ "${1:-}" = --fix ]; then
        fix=1
        shift
    fi
    if [ $# -eq 0 ]; then
        staged=1
        # shellcheck disable=SC2046
        set -- $(git diff --cached --name-only --diff-filter=ACMR)
    fi
    for f; do
        f=${f#"$root"/}
        case "$f" in *.rs) [ -f "$f" ] && rs="$rs $f" ;; esac
    done

    if [ -n "$rs" ]; then
        if command -v rustfmt >/dev/null 2>&1; then
            edition=$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^edition *= *"\([^"]*\)".*/\1/p' Cargo.toml)
            # shellcheck disable=SC2086
            if [ $fix = 1 ]; then
                rustfmt --edition "$edition" $rs || bad=1
            elif ! rustfmt --check --edition "$edition" $rs; then
                say "Run 'cargo fmt' to format the Rust code."
                bad=1
            fi
        else
            say "rustfmt is not installed. Skipped formatting."
        fi
    fi

    if command -v gitleaks >/dev/null 2>&1; then
        local out
        # shellcheck disable=SC2046
        if [ $staged = 1 ]; then
            out=$(gitleaks git $(gitleaks_args) --pre-commit --staged . 2>&1) || { printf '%s\n' "$out"; bad=1; }
        else
            for f; do
                [ -f "$f" ] || continue
                out=$(gitleaks dir $(gitleaks_args) "$f" 2>&1) || { printf '%s\n' "$out"; bad=1; }
            done
        fi
    else
        say "gitleaks is not installed, so the secret scan was skipped. $GITLEAKS_HINT"
    fi

    for f; do printf '%s\n' "${f#"$root"/}"; done | check_text || bad=1
    return $bad
}

stage_fast() {
    local changed steps="rules secrets"
    changed=$(changed_files)
    if [ -z "$changed" ]; then
        say "No changes compared to $(git rev-parse --short "$BASE")."
        run rules
        return
    fi
    # Changes to documentation alone need no build.
    if grep -q -v -E '^(docs/.*|.*\.md|LICENSE|\.github/ISSUE_TEMPLATE/.*)$' <<<"$changed"; then
        steps="$steps fmt clippy test deny advisories"
    fi
    grep -q '^ui/' <<<"$changed" && steps="$steps ui"
    grep -q -E '^(relay|agent)/' <<<"$changed" && steps="$steps java"
    grep -q -E '^(dev|\.githooks)/' <<<"$changed" && steps="$steps shell"
    # shellcheck disable=SC2086
    run_steps $steps
}

stage_full() {
    run_steps rules shell secrets-all java review fmt clippy test deny advisories-all ui mutants fuzz
}

stage_deep() {
    OCDECK_FUZZ_SECONDS=${OCDECK_FUZZ_SECONDS:-1200}
    run_steps proptests mutants-all fuzz
}

# For the commit-msg hook.
commit_message_hook() {
    local file=$1 subject body ident email bad=0
    body=$(grep -v '^#' "$file")
    subject=$(printf '%s\n' "$body" | sed -n '/[^[:space:]]/{p;q;}')
    check_message "$subject" "$body" "commit message" || bad=1
    ident=$(git var GIT_AUTHOR_IDENT)
    email=${ident#*<}
    email=${email%%>*}
    check_author "$email" "commit" || bad=1
    return $bad
}

usage() {
    sed -n '2,/^$/ s/^# \{0,1\}//p' "$0"
    say "Steps: $LOCAL_STEPS $HEAVY_STEPS"
}

main() {
    local stage=${1:-help}
    case "$stage" in
        help | -h | --help)
            usage
            exit 0
            ;;
        quick)
            shift
            stage_quick "$@"
            exit $?
            ;;
        commit-msg)
            commit_message_hook "$2"
            exit $?
            ;;
    esac
    BASE=$(base_commit)
    case "$stage" in
        fast | full | deep) "stage_$stage" ;;
        *)
            local step
            for step; do
                case " $LOCAL_STEPS $HEAVY_STEPS " in
                    *" $step "*) ;;
                    *)
                        say "Unknown step or stage: $step. Run 'dev/check.sh help'."
                        exit 2
                        ;;
                esac
            done
            run_steps "$@"
            ;;
    esac
    finish
}

main "$@"
