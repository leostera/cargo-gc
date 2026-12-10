# cargo-gc

One package, cargo-gc: a Cargo subcommand that wraps any Cargo command and collects the build
directory generationally afterwards. macOS, Linux and Windows: the platform-specific parts
(capturing Cargo's stderr, signals, exit statuses) live in src/wrapper/{unix,windows}.rs.
Check Windows locally with `cargo clippy --target x86_64-pc-windows-msvc` from a rustup
toolchain; CI runs the tests there.
Integration: direct to main, after local tests. Do not publish or tag releases without confirmation.
Releases are X.Y (v0.1, v0.2), never patch versions: Cargo.toml holds X.Y.0, and
`cargo-gc --version` prints X.Y.
Use Twig for sibling working checkouts (`git twig add -b <branch> ../<dir> HEAD`).

Run cargo fmt --all --check, cargo clippy --workspace --all-targets -- -D warnings,
and cargo test --workspace before committing. Also run the integration tests against a Cargo
with the other build directory layout, e.g.
`CARGO_GC_TEST_CARGO=$(rustup which --toolchain 1.99.1 cargo) cargo test --test cargo_gc`.

Invariants that must hold (see src/store.rs and its property tests):
- Removing an artifact may only ever cost a rebuild; never remove what is not a recognized unit
  or incremental cache, or, inside a kept unit, an object file of a superseded rustc
  invocation (src/objects.rs), and never remove while Cargo holds the profile directory's locks.
- A unit is outdated (src/outdated.rs) only for what is known: a package version no current
  lock file lists, a toolchain no current build uses, or an outdated unit it was built on.
  What cannot be read never makes a unit outdated, and what the current run used never is.
- Without a size cap, nothing used within the last `keep` generations is removed; the current
  generation is never removed.
- Cargo's stderr passes through byte for byte, except the log lines cargo-gc asked for.
When changing the store, plant a bug on purpose and check the property tests catch it.

specs/ holds spock specs (https://spock.leostera.dev): cargo_locks.spock, that cargo-gc
never collects while a Cargo builds, and store.spock, the store's guarantees. Run
`spock check specs/` whenever locking or the store changes, and check the real store against
its spec: `CARGO_GC_SPOCK_TRACES=<dir> cargo test --bin cargo-gc the_store_follows_its_spec`,
then `spock trace specs/store.spock <dir>/<trace>.jsonl --model traced` for each trace. If a
trace diverges from the spec, fix the code, or update and re-check the spec first; never
weaken an invariant to hide a bug. When the store or the locking changes, change its spec
and its trace test in the same commit. CI's specs job runs all of this.

Run `semguard check` (https://semguard.leostera.dev, rules in semguard.toml) before
committing: it holds Rust, TypeScript, Python, workflows and manifests to their packs' rules,
and CI fails on any finding. Fix a finding rather than baselining it; turn a rule off in
semguard.toml only with a comment saying why it does not fit.

README.md is for people using cargo-gc: what it gives them, install, use, settings, results
and practical caveats. It leads like the website: the tagline, the site's pitch at the largest
saving of any system, tauri's run as proof, then Install (the agent prompt first) and the
results. How it works, safety details and the overhead method go in
docs/how-it-works.md; how benchmarks are run, their machines and raw data, in bench/README.md.

Overhead claims come from hyperfine runs of real commands against plain Cargo; keep the
numbers in the README and docs/how-it-works.md honest and dated by what they measured. Size
claims come from bench/target-growth.ts results in bench/results/; the website reads them,
`bun run --cwd sites/cargo-gc.leostera.dev readme-table` writes the tables in README.md and
bench/README.md, and the site's tests check both, and the numbers the README quotes.

Other parts:
- skills/cargo-gc/SKILL.md: how agents use cargo gc; the website's /llms.txt embeds it.
- sites/cargo-gc.leostera.dev: the website, a Worker (`bun run --cwd sites/cargo-gc.leostera.dev
  test`, `dev`, `deploy`). Deploy only from clean, synced main, and only with confirmation.
- Releases: .github/workflows/release.yml on a `v*` tag, gated by the `release` environment;
  follow .agents/skills/cargo-gc-release/SKILL.md.
