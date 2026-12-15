# Contributing

[docs/architecture.md](docs/architecture.md) explains where things live in the code. Ideas for
later are in [ROADMAP.md](ROADMAP.md). Everything in the project is written in English.

## Build

You need Rust (through [rustup](https://rustup.rs)). The built UI is part of the repository, so
Rust is enough to build and run ocdeck.

```sh
cargo build
./target/debug/ocdeck
```

## Change the UI

The UI lives in `ui/` and uses Svelte. For changes there you need Node.js.

```sh
cd ui && npm install && npm run check && npm test && npm run build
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
cargo test               # unit tests of the core
node tests/api.cjs       # API and command line against the practice cluster
node tests/local.cjs     # run locally and redirect, with a real JVM on your machine
node tests/kafka.cjs     # Kafka with mTLS in the cluster and a real Kafka client on your machine
node tests/e2e.cjs       # drives the real UI against the practice cluster
dev/cluster-stop.sh      # stop the practice cluster
dev/cluster-down.sh      # remove the practice cluster
```

The UI test needs `playwright-core` (path in `PLAYWRIGHT_CORE`) and a Chromium (path in
`CHROMIUM_BIN`). It saves screenshots to the folder in `SHOTS`. The Kafka test creates its own
certificates (`openssl`, `keytool`) and also checks Java 11 and 17 with Docker.

Two tests make sure nothing leaves the machine. `tests/e2e.cjs` fails as soon as the UI talks to
anything other than the local ocdeck. `tests/api.cjs` fails as soon as a port can be reached
through a network address of the machine.

`dev/make-icons.py` creates the icons of the desktop window.

## Release a version

1. Raise the version in `Cargo.toml`, `app/Cargo.toml` and `app/tauri.conf.json`. Run
   `cargo build` once so `Cargo.lock` follows, and commit.
2. Push to `main`.

The workflows do the rest. Gitea creates the tag `v<version>` (`.gitea/workflows/tag.yml`), and
the mirror brings it to GitHub. GitHub Actions then builds ocdeck for Linux, macOS and Windows and
creates a release with the archives and their checksums. If the versions in the four files don't
match, Gitea creates no tag.

The build starts only once all checks from `.github/workflows/ci.yml` pass for exactly this
commit. If one fails, the tag stays without a release, and Gitea doesn't create it again. If it
was a fluke, run the "Release" workflow on GitHub again. If the code needs a change, raise the
version and start again at step 1.
