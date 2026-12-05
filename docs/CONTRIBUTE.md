# Contributing

## Tests

`just check` must pass before a commit; it runs formatting, clippy, `cargo deny` and all
tests. Behaviour changes come with tests, and bug fixes with a test that failed before:

- pure logic with a rule that holds for every input: a proptest next to the code;
- anything a user does: an end-to-end test in `crates/gelato/tests/` (see `tests/common` for
  the scratch world and local HTTP server).

`just coverage` reports line coverage per file; CI requires 80 % for the total and for every
file. `just coverage-html` then shows which lines no test reaches. Both need
`rustup component add llvm-tools-preview` and `cargo binstall cargo-llvm-cov`.

## Dead code

`gelato` is a binary crate with no library, so nothing counts as public API and the compiler
reports every unused function, type and field; `just lint` turns that into an error. Delete
dead code rather than silencing it: a function used only by tests is dead too. Unused
dependencies fail `just check` through `cargo shear` (`cargo binstall cargo-shear`).

## Code scanning

CodeQL (`.github/workflows/codeql.yml`) scans the Rust code and the workflows. It is the slowest
part of CI, so it runs only for pushes and pull requests that change `crates/`, `Cargo.toml`,
`Cargo.lock` or `.github/workflows/`, plus every Monday, when updated queries may find issues
in unchanged code. It isn't a required check: a docs-only pull request skips it and can still
merge.

Run it by hand, for example after changing its configuration:

```powershell
gh workflow run codeql.yml --ref <branch>
```

Findings appear on the pull request and under Security → Code scanning
(`gh api repos/usegelato/gelato/code-scanning/alerts`). Fix them, or dismiss them there with a
reason if they are false positives.

## Commits

Make atomic commits: each commit is one self-contained change that builds and passes
`just check` on its own.

- One logical change per commit. Keep refactors, formatting and behaviour changes in separate
  commits.
- Don't mix unrelated fixes; split them with `git add -p`.
- The message says what changed and why, so the commit can be reviewed, reverted or bisected
  alone.

## Releases

A merge to `main` that raises `version` in the workspace `Cargo.toml` releases that version.
Merges that keep it release nothing, so bump it in a pull request whenever what has landed since
the last release is worth shipping to users (Semantic Versioning, still below 1.0):

- **Patch** (`0.2.0` -> `0.2.1`): bug fixes only.
- **Minor** (`0.2.1` -> `0.3.0`): new commands, flags or behaviour, or anything users or their
  scripts may notice.

Run `cargo update -w` after the bump so `Cargo.lock` matches, and bump in its own commit.

The release workflow (`.github/workflows/release.yml`) sees that `v<version>` has no tag yet,
runs the CI checks on the commit, builds both targets with `just dist`, and publishes a GitHub
release with `gelato-<target>.zip` for each, tagging the commit and generating notes from the
commits. `gelato update` and `install.ps1` pick it up from there. If a check fails, nothing is
published and no tag is made: the next merge to `main` tries the release again.
