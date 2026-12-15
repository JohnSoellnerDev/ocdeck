# Working in this repository

Read [docs/architecture.md](docs/architecture.md) before structural changes, and update it when
module layout or data flow changes. Build, test, UI, Java helper and release commands live in
[CONTRIBUTING.md](CONTRIBUTING.md).

## Writing style

Everything in this repository is written in English. That covers docs, UI labels, error messages,
CLI help, code comments, test names, demo services, commit messages and CI.

- Use plain, direct language and short sentences.
- Skip filler words ("just", "simply", "really", "please").
- Avoid em dashes, mid-sentence colons and semicolons in prose. A colon before a list or code block
  is fine, and `message: {error}` chaining is fine.
- Keep busy port wording consistent ("in use").
- UI labels quoted in `docs/*.md` must match the UI text.
- Keep the project independent of any employer or workplace. Never mention companies, company
  machines or networks, or colleagues. Use neutral words like "machines that block unsigned
  downloads", "a private network", "others" or "users".

## Pull requests and commits

- Use Conventional Commits (`feat:`, `fix:`, `refactor:`, `docs:`, `test:`, `ci:`, `chore:`).
- Open pull requests on Gitea and let the maintainer merge them so merge commits keep the
  maintainer's commit identity.
- Never push unreleased security fixes to a Gitea branch, because the push mirror publishes every
  branch to GitHub.
