# Security

ocdeck runs `oc` on your machine with your active cluster login. Security fixes go into the latest
release.

## Reporting a vulnerability

Report security issues privately through GitHub instead of opening a public issue:

<https://github.com/JohnSoellnerDev/ocdeck/security/advisories/new>

Include the ocdeck version, your operating system, steps to reproduce and the impact you see.

## Security boundary

- ocdeck listens on `127.0.0.1` only.
- Every request to the local API requires the per-start token and checks `Host` and `Origin`.
- Read-only mode blocks mutating calls inside ocdeck, without changing your cluster permissions.
