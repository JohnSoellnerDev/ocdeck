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
- Say "in use" for a port that something else holds.
- UI labels quoted in `docs/*.md` must match the UI text.
- Keep the project independent of any employer or workplace. Never mention companies, company
  machines or networks, or colleagues. Use neutral words like "machines that block unsigned
  downloads", "a private network", "others" or "users".

## Checks

`dev/check.sh` holds every check. [CONTRIBUTING.md](CONTRIBUTING.md#checks) explains its stages
and the tools it needs.

- A change is done when `dev/check.sh fast` passes. Claude Code runs it in its Stop hook.
- When a check fails, fix the code or the test. The checks, their settings and the files under "The
  checks themselves" in `dev/review-paths.txt` stay as they are. If a check looks wrong, ask the
  maintainer.
- After three failed rounds on the same check, stop and tell the maintainer what fails.
- A bug fix comes with a test that fails without the fix.
- Put Rust unit tests in `tests/unit/<module>.tests.rs` and property tests in
  `tests/property/<module>.proptests.rs`. Mirror the folders under `src/`. For a `mod.rs`, use
  the folder name. Load the files as child modules with `#[cfg(test)]` and `#[path]`, as in
  [CONTRIBUTING.md](CONTRIBUTING.md#tests).
- Code that reads input from pods, the cluster or files gets a property test in a `proptests`
  module. Set the regression file with `crate::strategies::config`. If the code parses text,
  it also gets a fuzz target in `src/fuzz.rs`.
- Where a lint must give way, write `#[expect(lint, reason = "...")]`.
- Lock files, `ui/dist` and the `.class` files come from cargo, npm, the UI build and javac.
  Fixtures in `tests/fixtures/` are saved data of past releases. Add new ones next to them.
- Run `oc` and `kubectl` against the practice cluster, with `KUBECONFIG=.dev/kubeconfig`.

## Pull requests and commits

- Use Conventional Commits (`feat:`, `fix:`, `refactor:`, `docs:`, `test:`, `ci:`, `chore:`).
- Open pull requests on Gitea and let the maintainer merge them so merge commits keep the
  maintainer's commit identity.
- Name the files that `dev/check.sh review` lists in the pull request, so the maintainer reviews
  them closely.
- Never push unreleased security fixes to a Gitea branch, because the push mirror publishes every
  branch to GitHub.
