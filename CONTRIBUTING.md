# Contributing

[docs/architecture.md](docs/architecture.md) explains where things live in the code. Ideas for
later are in [ROADMAP.md](ROADMAP.md). Everything in the project is written in English, and commits
follow [Conventional Commits](https://www.conventionalcommits.org/).

## Build and checks

You need Rust (through [rustup](https://rustup.rs)) at or above `rust-version` in `Cargo.toml`.
The MSRV only moves forward in minor releases. The built UI is part of the repository, so Rust is
enough to build and run ocdeck.

```sh
cargo build
./target/debug/ocdeck
```

Before opening a pull request, run:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --locked -p ocdeck -- -D warnings
cargo test --locked -p ocdeck
cargo-deny --workspace check
```

On macOS, Windows, or Linux with WebKitGTK installed, also check `ocdeck-app`:

```sh
cargo clippy --all-targets --locked -p ocdeck-app -- -D warnings
```

## Change the UI

The UI lives in `ui/` and uses Svelte. For changes there you need Node.js.

```sh
cd ui && npm ci && npm run check && npm test && npm run build
```

Commit `ui/dist` together with your change. CI builds the UI again and fails if `ui/dist`
doesn't match the source.

## Change the Java helpers

ocdeck ships two small Java programs as compiled classes, so that it builds without a JDK. The
relay in `relay/` forwards cluster traffic to your machine, and the agent in `agent/` makes Kafka
reachable. After a change, compile them again and commit the classes.

```sh
javac --release 8 -d relay relay/OcdeckRelay.java
javac --release 8 -d agent agent/OcdeckHosts.java
javac --release 18 -cp agent -d agent agent/OcdeckResolver.java
```

CI compiles them with JDK 21 and compares the result byte by byte, so use JDK 21 as well.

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
