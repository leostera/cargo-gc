---
name: cargo-gc-release
description: >-
  Release cargo-gc end to end: prepare a stable version and changelog, integrate tested code, push the immutable tag, publish GitHub archives and checksums, the Homebrew formula and the Scoop manifest, update and deploy the website, and verify what was published. Use when shipping cargo-gc or finishing or recovering its release pipeline.
license: MIT
---

# Release cargo-gc

This skill is a procedure, not permission to publish. Get the owner's explicit approval for
pushing the tag, approving the `release` environment, and deploying the website. Credentials
being available does not authorize publication, and never approve your own confirmation.

Read AGENTS.md, .github/workflows/{ci,release}.yml and scripts/ before acting.

## 1. Scope

- Choose the version with the owner: `VERSION=X.Y`, `TAG=vX.Y`. Releases are 0.1, 0.2 and so
  on, never patch versions; Cargo.toml holds `X.Y.0`, and `cargo-gc --version` prints `X.Y`.
- Work in the real main clone (`~/Developer/github.com/leostera/cargo-gc/main`), clean and
  equal to fresh origin/main. Ship what is on main; do not invent fixes.
- `gh release list` and `git tag -l` must not have the tag yet. crates.io's latest version
  must be below the new one. 0.3.0 is taken (published by mistake and yanked), so the release
  after 0.2 is 0.4.
- The `release` environment on GitHub must still require a reviewer.

## 2. Prepare

- Set `[workspace.package] version` in Cargo.toml to `X.Y.0` and run `cargo check` so
  Cargo.lock follows.
- Move Unreleased in CHANGELOG.md into `## [X.Y] — YYYY-MM-DD`, leaving an empty
  `## Unreleased`. `python3 scripts/release-notes.py X.Y` must print it.
- Run `python3 scripts/check-release-version.py X.Y`.
- Leave the install instructions alone: they name no version, and since v0.1 the formula and
  the Scoop manifest install the latest release's archives.

## 3. Validate and integrate

Run what CI runs: fmt, strict clippy, workspace tests, the integration tests against Cargo
1.99 (flat layout) and 1.89 (the oldest Cargo, which logs units from another module), the
1.89 build, `python3 -m unittest discover -s scripts`, the bench
typecheck and the site's typecheck, tests and build. Commit, push main, and wait for the
exact commit's CI to pass on macOS, Linux and Windows.

## 4. Tag and build

```sh
git fetch origin
test -z "$(git status --porcelain)"
test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
python3 scripts/check-release-version.py "$VERSION"
git tag -a "$TAG" -m "cargo-gc $TAG"
git push origin "refs/tags/$TAG"
```

Never move or recreate a pushed tag without the owner's explicit yes, and never once its
release is published; cancel the waiting run first. The release workflow tests and builds
macOS arm64 and x86_64, Linux x86_64 and arm64 (Ubuntu 22.04, for its glibc baseline) and
Windows x86_64 (static C runtime, checked by scripts/check-windows-binary.ps1), then waits on
the `release` environment. Find the run for this tag's commit and wait for every build job. `gh run watch`
never exits while the run waits on the environment: read the jobs with
`gh run view <id> --json jobs` instead.

## 5. Verify the archives before approving

Download the run's artifacts. Each archive holds the binary, LICENSE, README.md and
CHANGELOG.md. Run the archive's binary on this Mac (`cargo-gc --version`, and one
`cargo gc build` in a scratch project), and record the SHA-256 of each archive. Running the
x86_64 binary under Rosetta is not Intel hardware coverage; say so.

## 6. Publish

Send the owner the hashes and the run's link. Only the owner approves the `release`
environment, on the run page; never approve it yourself. The publish job creates the
GitHub release with the archives, SHA256SUMS and the formula, then commits
Formula/cargo-gc.rb and bucket/cargo-gc.json to main. Check the release's assets, that it is
the latest stable release, and that its tag is the commit you tested.

## 7. Verify the public channels

- Download the published assets, `sha256sum -c SHA256SUMS`, and compare with step 5.
- Fast-forward main past the bot's commit, and check the formula's and manifest's URLs and
  hashes against the archives.
- `HOMEBREW_NO_AUTO_UPDATE=1 brew tap leostera/cargo-gc https://github.com/leostera/cargo-gc`
  then `brew fetch --formula leostera/cargo-gc/cargo-gc`, and check the cached archive's hash
  and `--version`. Homebrew 7 refuses an untrusted tap's formula: `brew install
  leostera/cargo-gc/cargo-gc` trusts it, `brew fetch` does not, so run
  `brew trust --formula leostera/cargo-gc/cargo-gc` first. Afterwards untap, and drop the
  trust entry (`~/.homebrew/trust.json` stores it as
  `https://github.com/leostera/cargo-gc/cargo-gc`) if neither was there before. Do not
  replace the owner's installed cargo-gc without asking.
- The bot's commit does not start CI (a push with the workflow's token never does): the next
  push to main runs it on the new formula and manifest, and the site's tests check them.

## 8. Publish to crates.io

The release workflow does not publish there. From a clean checkout of the tag (the bot's
commit after it changes only the formula and the manifest), run `cargo publish -p cargo-gc`,
then check that `cargo search cargo-gc --limit 1` shows the new version and
`cargo owner --list cargo-gc` shows leostera. A published version can be yanked, never
replaced or reused.

## 9. Deploy the website

From clean, synced main only: `bun run --cwd sites/cargo-gc.leostera.dev deploy`. The
config pins the leostera account and the `cargo-gc-site` Worker on cargo-gc.leostera.dev.
Check that `/` returns the page and `/llms.txt` the onboarding for the new version.

## 10. Report

Report each channel as done or not: tag, GitHub release and checksums, Homebrew, Scoop,
crates.io, website, with the CI and release run IDs and the archive hashes. If a step fails,
keep the first failure and diagnose it; finish the remaining steps without recreating the
release.
