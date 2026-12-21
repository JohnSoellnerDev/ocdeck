# Contributing

[docs/architecture.md](docs/architecture.md) explains where things live in the code. Ideas for
later are in [ROADMAP.md](ROADMAP.md). Everything in the project is written in English, and commits
follow [Conventional Commits](https://www.conventionalcommits.org/).

## Build

You need Rust (through [rustup](https://rustup.rs)) at or above `rust-version` in `Cargo.toml`.
The MSRV only moves forward in minor releases. The built UI is part of the repository, so Rust is
enough to build and run ocdeck.

```sh
cargo build
./target/debug/ocdeck
```

## Checks

All checks are in `dev/check.sh`. The Git hooks, the Claude Code hooks and CI run the same script,
so a change that passes here passes CI as well.

```sh
dev/check.sh fast          # before a push: lints, tests and the checks that fit what changed
dev/check.sh full          # every step CI runs, with mutants and a short fuzz run
dev/check.sh deep          # every mutant, long fuzz runs and many property cases (hours)
dev/check.sh clippy test   # single steps by name
dev/check.sh help          # stages, steps and settings
```

| Step | Checks | Needs |
| --- | --- | --- |
| `rules` | Writing rules in all text, no ignored or skipped tests in new lines, Conventional Commits and the author address of new commits | git |
| `shell` | The scripts of the checks and hooks | shellcheck |
| `secrets`, `secrets-all` | Secrets in new commits and files, or in the whole history | gitleaks |
| `fmt`, `clippy`, `test` | Formatting, lints, and the unit, fixture, property and fuzz input tests | Rust |
| `clippy-app` | Lints of the desktop app | macOS, Windows, or Linux with WebKitGTK |
| `deny` | Licenses, duplicate crates and crate sources | cargo-deny |
| `advisories`, `advisories-all` | Known vulnerabilities, in the lock files that changed or in all | cargo-deny, npm |
| `ui` | UI checks and tests, and that `ui/dist` is the build of `ui/` | Node.js |
| `java` | The relay and agent classes match their source | JDK 21 |
| `review` | Lists changed files that need a careful human review (`dev/review-paths.txt`) | git |
| `mutants`, `mutants-all` | Mutation tests for the code that changed since main, or for all code | cargo-mutants |
| `fuzz` | Each fuzz target in `fuzz/` | nightly Rust, cargo-fuzz |
| `proptests` | The property tests with 20000 cases each | Rust |

A step whose tool is missing is skipped with a note. CI runs every step. Install the tools with:

```sh
cargo install --locked cargo-deny cargo-mutants cargo-fuzz
rustup toolchain install nightly
```

gitleaks and shellcheck come from their release pages or a package manager.

### Hooks

Turn on the Git hooks once per clone:

```sh
git config core.hooksPath .githooks
git config ocdeck.authorEmail "<the address you commit with>"
```

`pre-commit` checks formatting, secrets and the writing rules of the staged files. `commit-msg`
checks the message and the author address. `pre-push` runs `dev/check.sh fast`.

Claude Code reads `.claude/settings.json`. After each edit it runs `dev/check.sh quick --fix` on
the file. When it wants to finish with uncommitted or new changes, it runs `dev/check.sh fast` and
keeps working until that passes, for up to three rounds. Then it stops and reports what fails.
[AGENTS.md](AGENTS.md) has the rules for AI agents.

### Builds on another machine

`git config ocdeck.runner CMD` runs the heavy steps (builds, tests, mutants, fuzz) through `CMD`.
`CMD` is a shell command that gets the command line to run as `$1`, for example a script that
copies the repository to a faster machine and runs it there. `OCDECK_JOBS` sets the number of
build and test threads.

### Property tests, fuzzing and mutants

Property tests live in `tests/property/` and use the strategies in `src/strategies.rs`.
`cargo test` runs 256 cases each and `dev/check.sh proptests` runs 20000. Proptest normally
locates regression files from the path to `src/lib.rs`. Our tests live outside `src/`, so
set the path at the start of each `proptest!` block. For example, in
`tests/property/localrun/setup.proptests.rs` use the following attribute.

```rust
#![proptest_config(crate::strategies::config("proptest-regressions/localrun/setup.txt"))]
```

Commit any new regression file with the fix so each run replays the case.

The fuzz targets in `fuzz/fuzz_targets/` call the functions in `src/fuzz.rs`. `dev/check.sh fuzz`
runs each target for 60 seconds (`OCDECK_FUZZ_SECONDS`), starting from the inputs in
`fuzz/seeds/`. An input that breaks the code lands in `fuzz/artifacts/`. Copy it to
`fuzz/regressions/<target>/` and fix the code. `cargo test` runs every file in `fuzz/seeds/` and
`fuzz/regressions/`.

`dev/check.sh mutants` changes the code that differs from main in small ways, like `<` to `<=`,
and expects a test to fail for each change. A mutant that no test catches is listed in
`target/mutants-diff/mutants.out/missed.txt`. Add a test that catches it. `.cargo/mutants.toml` leaves out code
that only tests use.

### CI

`.github/workflows/ci.yml` runs the steps on every push to GitHub, and Gitea shows the result as
"GitHub CI" on the pull request. `.github/workflows/deep.yml` runs the deep stage every week and
lists the missed mutants in its summary. `.github/workflows/security.yml` checks all dependencies
for known vulnerabilities every week.

## Change the UI

The UI lives in `ui/` and uses Svelte. For changes there you need Node.js.

```sh
cd ui && npm ci && npm run check && npm test && npm run build
```

Commit `ui/dist` together with your change. `dev/check.sh ui` builds the UI again and fails if
`ui/dist` doesn't match the source.

`npm run check` type-checks with TypeScript 7. TypeScript 7 reads `.svelte` files only through
`@sveltejs/ts-content-mapper`, the `contentMappers` entry in `ui/tsconfig.json`. Without it the
check stops with an error.

## Change the Java helpers

ocdeck ships two small Java programs as compiled classes, so that it builds without a JDK. The
relay in `relay/` forwards cluster traffic to your machine, and the agent in `agent/` makes Kafka
reachable. After a change, compile them again and commit the classes.

```sh
javac --release 8 -d relay relay/OcdeckRelay.java
javac --release 8 -d agent agent/OcdeckHosts.java
javac --release 18 -cp agent -d agent agent/OcdeckResolver.java
```

`dev/check.sh java` compiles them with JDK 21 and compares the result byte by byte, so use JDK 21
as well.

## Tests

The tests run against a small practice cluster (kind in Docker) with demo services. Everything
for it goes to `.dev/`, and your `~/.kube/config` stays untouched.

```sh
dev/cluster-up.sh        # create the practice cluster or start it again
cargo test               # unit and saved-data fixture tests of the core
node tests/api.cjs       # API and command line against the practice cluster
node tests/local.cjs     # run locally and redirect, with a real JVM on your machine
node tests/kafka.cjs     # Kafka with mTLS in the cluster and a real Kafka client on your machine
node tests/e2e.cjs       # drives the real UI against the practice cluster
dev/cluster-stop.sh      # stop the practice cluster
dev/cluster-down.sh      # remove the practice cluster
```

Rust unit tests live in `tests/unit/` and property tests in `tests/property/`. Mirror the folders
under `src/` and use the module name in the file name. For a `mod.rs`, use the folder name.

| Module | Unit tests | Property tests |
| --- | --- | --- |
| `src/http.rs` | `tests/unit/http.tests.rs` | `tests/property/http.proptests.rs` |
| `src/local/jvm.rs` | `tests/unit/local/jvm.tests.rs` | `tests/property/local/jvm.proptests.rs` |
| `src/debug/mod.rs` | `tests/unit/debug/debug.tests.rs` | `tests/property/debug/debug.proptests.rs` |

Load each file as a child module so the tests can call private functions. The path starts in
the folder of the source file. For example, `src/local/jvm.rs` ends with these lines.

```rust
#[cfg(test)]
#[path = "../../tests/unit/local/jvm.tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/property/local/jvm.proptests.rs"]
mod proptests;
```

Run `cargo test local::jvm::` for both files or `cargo test proptests::` for all property tests.
Cargo builds each Rust file directly under `tests/` as an integration test. Keep unit and
property tests in their subfolders so that Cargo only builds them as part of the library.
UI tests sit next to their code as `*.test.ts` files.

The UI test needs `playwright-core` (path in `PLAYWRIGHT_CORE`) and Chromium (path in
`CHROMIUM_BIN`). It saves screenshots to the folder in `SHOTS`. The Kafka test creates its own
certificates (`openssl`, `keytool`) and also checks Java 11 and 17 with Docker.

Two tests make sure nothing leaves the machine. `tests/e2e.cjs` fails as soon as the UI talks to
anything other than the local ocdeck. `tests/api.cjs` fails as soon as a port can be reached
through a network address of the machine.

When a saved settings or profile field changes, add a fixture under `tests/fixtures/` and keep
older files loading cleanly. `dev/make-icons.py` creates the icons of the desktop window.

## Release a version

1. Raise `version` under `[workspace.package]` in `Cargo.toml`, run `cargo check` so `Cargo.lock`
   follows, move `[Unreleased]` in `CHANGELOG.md` under the new version heading, and commit with
   `chore: version <version>`.
2. Merge the pull request into `main` on Gitea.

The workflows do the rest. Gitea creates the tag `v<version>` (`.gitea/workflows/tag.yml`), and
the mirror brings it to GitHub. GitHub Actions then runs `.github/workflows/ci.yml`, builds ocdeck
for Linux, macOS and Windows, attaches checksums and build provenance attestations, and publishes
the release using the matching section from `CHANGELOG.md`.

If a release check fails, the tag stays without a release, and Gitea doesn't create it again. If
it was a transient runner error, run the "Release" workflow on GitHub again. If the code needs a
change, raise the version and start again at step 1.
