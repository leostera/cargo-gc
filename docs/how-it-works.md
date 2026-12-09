# How cargo-gc works

The [README](../README.md) says what cargo-gc does for you. This is how it decides what to
remove, why removing it only ever costs a rebuild, and what it costs to run.

## Which units a build uses

While planning a build, Cargo checks every unit in the graph, fresh or not. With
`CARGO_LOG=cargo::compiler::fingerprint[prepare_target]=debug`, it logs each unit's
fingerprint path to stderr; Cargo 1.95 and older log it from
`cargo::core::compiler::fingerprint`, so cargo-gc asks for both. cargo-gc sets that, reads
Cargo's stderr, and removes those lines before they reach you. On macOS and Linux, Cargo's
stderr is a pseudo-terminal, so colors and progress bars behave as they do without cargo-gc.
On Windows, it is a pipe, and cargo-gc tells Cargo what a console would: colors, a progress
bar, and its width. Units that builds outside cargo-gc wrote since it last looked count as
used too.

## Outdated units

Cargo builds against what `Cargo.lock` says. A unit built from a package
version no lock file lists any more, or by a toolchain no build uses any more, is only used
again if an old lock file comes back, and so is everything built on it. After every run,
cargo-gc removes those: the old version of a bumped dependency, every crate built on it,
workspace crates included, and their incremental caches, whatever `--keep` says. It reads this
from what Cargo already writes: its log names each unit's package and version, each unit's
fingerprint names the rustc that built it and the units it was built on, and the lock files
are those above the packages a run built from source. What it cannot read, it leaves to
generations. Replaying 61 consecutive commits of
[nushell](https://github.com/nushell/nushell), `target/debug` ended at 6.9 GiB through
cargo-gc, and never went above 8.6 GiB, against 32.0 GiB with plain Cargo; a clean build takes
6.1 GiB.

## Generations

This borrows the generational store from
[oxc_cache](https://github.com/oxc-project/oxc/pull/30098): every artifact carries the newest
generation that used it, and collection drops what no generation in the last `--keep` used,
then whole generations, oldest first, while a profile directory is over `--max-size`. The
current generation is always kept, with everything the last run used, so `--max-size` never
takes what a build needs: a build bigger than the cap leaves its directory over it.

A generation is a run that used a unit no earlier run used. New hashes are what grow a build
directory, so they are what ages artifacts: recompiling after an edit, or switching between
configurations cargo-gc has already seen, ages nothing. Generations collect what outdated
units do not cover, like the units of a feature or `RUSTFLAGS` no recent generation used.

## Object files of earlier compiles

On macOS, debug builds keep each codegen unit's object
file next to a unit's outputs, for debuggers and backtraces (`split-debuginfo=unpacked`), and
with incremental compilation rustc names them per invocation and never deletes the old ones.
So every recompile after a source change leaves another full set of objects in a unit that is
still in use: in [nushell](https://github.com/nushell/nushell), 46 commits that only changed
source grew `target/debug` by 5.9 GiB without adding a unit; with cargo gc, by none. cargo-gc
removes the sets of earlier invocations from every unit it keeps, as soon as a later one
finished. A set is current when one of its objects was written after the unit's last compile
started; when that cannot be told, everything is kept.

## Safety

The worst a removal can do is cost a rebuild: Cargo checks every unit's
fingerprint, and rebuilds whatever is missing.

- Artifacts are removed only while cargo-gc holds Cargo's locks on the profile directory, and
  never while Cargo is building in it. It holds every lock any Cargo takes there, creating a
  lock file it does not find: Cargo 1.98 and older take `.cargo-lock`, and 1.99 and newer
  `.cargo-build-lock` in a separate `build-dir`. Each unit is moved out in one rename, its
  fingerprint first, so Cargo never sees half a unit. specs/cargo_locks.spock checks the
  locking against every interleaving with those Cargos' builds.
- Only units and incremental caches it recognizes are touched, and inside units it keeps,
  only object files of earlier rustc invocations: never uplifted binaries, `target/doc`,
  scratch directories such as the `target/tmp` that tests write, or anything else in
  `target/`. Symlinks inside a profile directory are never followed: a profile with a symlink
  at one of Cargo's or cargo-gc's directories or lock files is skipped with a warning.
- What cargo-gc knows is kept in `<profile>/.cargo-gc/`. If that is lost or unreadable,
  cargo-gc starts over: it adopts what is on disk and removes nothing until it has seen
  generations of its own.

Both build directory layouts are supported: `build/<package>/<hash>/` in newer Cargo, and
`.fingerprint/`, `deps/` and `build/<package>-<hash>/` in older ones.

## Overhead

A no-op `cargo build --locked` of nushell, with 917 units and 6.9 GiB in `target/debug`, takes
952ms through cargo-gc against 945ms without (medians of 60 runs each, in 4 alternating
rounds, on an Apple M4 Pro with 12 cores, with other processes busy). A run that built no new
units lists the profile directory and reads a few files; after one that did, cargo-gc also
reads the fingerprint of every unit. Any build that compiles something hides it.

## Limitations

- A git dependency that moves to a new commit at the same version is not outdated by
  `Cargo.lock`, which lists the same name and version: its earlier builds stay until no build
  in the last `--keep` generations used them.
- Incremental caches of crates still in use stay, one for each build cargo-gc keeps; in
  codex's run on Linux they grew from 8.4 to 42.6 GiB.

- On Windows, programs that `cargo run` and `cargo test` start see a pipe for stderr, not a
  console, and `--max-size` counts file lengths rather than allocated space.
- It relies on the wording of one Cargo debug log line. If a Cargo release changes it,
  cargo-gc warns that Cargo built units its log did not name, and removes nothing. A build
  that compiles nothing, like `cargo build` in a package that has only examples, is not
  warned about.
- Units that only commands outside cargo-gc use, and that those commands do not rebuild, age
  out and are rebuilt when next needed. The usual case is rust-analyzer's `cargo check`; give
  it its own directory with `"rust-analyzer.cargo.targetDir": true`, or run its check through
  `cargo gc` with `rust-analyzer.check.overrideCommand`.
- A binary built before a crate it uses was recompiled, and not rebuilt since, loses the
  debug info of that crate's code, as its objects go: rebuild it to debug it.
- Switching to a branch whose `Cargo.lock` differs removes what only the other lock file can
  use, so switching back rebuilds it. Give a long-lived branch its own worktree.
- Building one target directory with two toolchains, say stable and nightly, removes what the
  other one built on each switch. Give the second toolchain its own `--target-dir`.
- Units built before cargo-gc tracked a directory have no known package version, so only
  generations and `--unused` remove them.
- An incremental cache counts as used when rustc writes it. A crate that is not recompiled
  for `--keep` generations loses its cache, and compiles once from scratch when next edited.
  rustc's cache names cannot be traced to units, so a crate keeps as many caches as it has
  units left, the newest: when two crates share a name, a wrong guess costs the same.
