# Changelog

All notable user-facing changes to ocdeck are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Rewrote the UI, CLI output, error messages and documentation in English and split the README into
  topic pages under `docs/` (including `docs/architecture.md`).
- Old `ocdeck-profil:` share lines and German IntelliJ prepare configurations remain supported.
- Declared Rust 1.90 as the minimum supported Rust version (MSRV) and added `rustfmt`, Clippy,
  `cargo-deny` and kind-based integration tests to CI.
- The experimental desktop window (`app/`) needs Rust 1.92, because Tauri 2.13 does. ocdeck itself
  still builds with Rust 1.90.
- Added `dev/check.sh`, which the Git hooks, the Claude Code hooks and CI share. It adds secret
  scanning, property tests, fuzz targets and mutation tests, and a weekly run of the long checks.

### Fixed

- Hardened port-forward restarts, crash watching behind offline clusters, and external forwards on
  CRI-O pods without a shell.
- Hardened local runs, traffic redirects, Kafka TLS routing, debugging rollback and Actuator logger
  exposure against concurrent workload changes and stale pods.
- Kept Secret values hidden in the local run preview and reported missing ConfigMaps, Secrets and
  unexportable env variable names clearly.
- Refused version mismatches cleanly in `ocdeck up` and `ocdeck local` with a pointer to
  `ocdeck quit`.
- Fixed stale-response races in the container file browser, dialogs and uploads.
- Added the Windows `.ico` icon so the experimental desktop app (`ocdeck-app`) builds on Windows.
- Updated `serde_json`, `cookie` and `url` in `Cargo.lock` to resolve RustSec advisories.
- Fixed a panic on a chunked HTTP answer from a pod with a huge chunk size, and local run IDs that
  were too long for workloads with long names.
- Read numbers in JSON exactly, so large numbers in the state ocdeck saves on a workload stay the
  same.

## [0.9.0] - 2026-12-04

### Added

- Reach Kafka in the cluster from a local start, including mTLS.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.8.3...v0.9.0

## [0.8.3] - 2026-12-04

### Added

- Include the JVM's own properties when starting locally.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.8.2...v0.8.3

## [0.8.2] - 2026-12-03

### Fixed

- Handle relative `spring.config.import` paths and recognize the Maven module for a local start.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.8.1...v0.8.2

## [0.8.1] - 2026-12-03

### Fixed

- Recognize a running local app when IPv6 is enabled.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.8.0...v0.8.1

## [0.8.0] - 2026-12-03

### Added

- Run a service locally with the cluster's config and redirect cluster traffic to it.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.7.0...v0.8.0

## [0.7.0] - 2026-12-03

### Added

- Debug from the first line of startup code while the pod waits for IntelliJ.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.6.0...v0.7.0

## [0.6.0] - 2026-12-03

### Added

- Pod diagnosis, Java debugging in pods, automatic IntelliJ connection and runtime log levels.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.5.1...v0.6.0

## [0.5.1] - 2026-12-02

### Fixed

- Keep switches in the settings menu aligned.

**Full Changelog:** https://github.com/JohnSoellnerDev/ocdeck/compare/v0.5.0...v0.5.1

## [0.5.0] - 2026-12-02

### Added

- Browse namespaces, pods, logs, shell, ConfigMaps, Secrets and container files.
- Save and share port-forward profiles, including external addresses through a pod.
- Cross-platform builds for Linux, macOS and Windows.
