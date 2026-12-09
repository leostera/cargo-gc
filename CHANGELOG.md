# Changelog

## Unreleased

- Refuses to follow symlinks inside a profile directory (`incremental`, `build`,
  `.fingerprint`, `deps`, `examples`, `.cargo-gc`, `.cargo-gc/trash`, lock files, state
  files, and unit `out/` directories): a profile with a symlink there is skipped with a
  warning, and nothing outside the build directory is read, written or removed
  ([#3](https://github.com/leostera/cargo-gc/issues/3), reported by @Oldrich333).
- Updated `serde_json` to 1.0.157 (RUSTSEC-2026-0650, also noted in #3).
- Sizing artifacts (for `--max-size` and reporting) and emptying the trash now run across
  multiple threads, and `Trash::take` renames before creating the trash directory
  ([#2](https://github.com/leostera/cargo-gc/issues/2), by @cantoramann).
- cargo-gc creates a Cargo lock file it does not find, and holds it too, rather than skipping
  it. In a separate `build-dir`, Cargo 1.99 and newer hold only `.cargo-build-lock`, which
  they create on their first build there. A build-dir an older Cargo left with only
  `.cargo-lock` could be collected while that first build ran, which could fail it rather
  than cost a rebuild. Found by model checking specs/cargo_locks.spock.

## [0.2] — 2026-12-01

- `cargo gc run`, `test` and `bench` collect only directories Cargo builds into. A program
  they start writes to the same stderr as Cargo's log, so a line it printed in that log's
  format made cargo-gc collect whatever directory it named, without any lock
  ([#1](https://github.com/leostera/cargo-gc/issues/1), reported by @cantoramann).
- cargo-gc is published on crates.io.

## [0.1] — 2026-11-28

The first version.

- `cargo gc <command>` runs any Cargo command with its output, colors, progress bar and exit
  code unchanged, then collects its build directory generationally: what no build in the
  last `--keep` generations (default 8) used is removed. `--max-size` also removes the
  oldest generations while a profile directory is over a size. `--unused` removes what no
  command run through cargo gc has used, to reclaim space in a build directory that grew
  before it. `cargo gc` alone collects without building.
- Cargo config files can set `--keep` and `--max-size` as `gc.keep` and `gc.max-size`: a
  project's `.cargo/config.toml`, or `~/.cargo/config.toml` for every project, found as Cargo
  finds them. `CARGO_GC_KEEP` and `CARGO_GC_MAX_SIZE` override them, and flags override both.
- Units built from package versions no `Cargo.lock` lists any more, or by a toolchain no build
  uses any more, are removed after the first run that moved on, with everything built on them
  and their incremental caches, whatever `--keep` says: a dependency bump no longer leaves
  its old builds behind for `--keep` generations.
- Object files that later rustc invocations superseded are removed from the units that stay:
  on macOS, debug builds keep every compile's object files, so editing and rebuilding grew a
  build directory without bound.
- Removal only ever costs a rebuild: only recognized units, incremental caches and superseded
  object files go, only while cargo-gc holds Cargo's locks on the profile directory, one
  rename per unit, fingerprint first.
- Both build directory layouts: `build/<package>/<hash>/` (Cargo 1.100 and newer) and
  `.fingerprint/`, `deps/`, `build/<package>-<hash>/` (older Cargo).
- macOS, Linux and Windows, with Cargo 1.89 and newer: CI runs the integration tests against
  Cargo 1.89 too.
- If Cargo builds units its log does not name, as a Cargo release that changed its log would,
  cargo-gc warns and removes nothing. A build that compiles nothing is not warned about.
- A GitHub Action, `leostera/cargo-gc@main`, that installs cargo-gc (building it once per
  runner OS, then from its cache), and can cache the build directory between runs while
  cargo gc keeps it collected.
