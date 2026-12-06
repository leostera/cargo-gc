#!/usr/bin/env bun
/**
 * How big does a build directory get as a project's history moves forward, with plain Cargo
 * and with cargo gc?
 *
 * Replays a project's last commits on its first-parent history, oldest first: every commit
 * (`--commits all`), or only those that changed Cargo.lock (`--commits lockfile`). At each, it
 * runs the same Cargo command twice, each in its own checkout and target directory: plain
 * (`cargo <command>`) and through cargo gc (`cargo-gc gc <command>`, as Cargo runs it). Build
 * scripts can write into the sources, as rustdesk's writes src/version.rs; in a shared checkout,
 * the second build's writes made the first build compile again at the next step. After each, it
 * records the
 * profile directory's size on disk, how much of it is incremental caches, how many units it
 * holds, how long the command took, and what the step changed: Cargo.lock, manifests, or only
 * other files. Results are written after every step, so an interrupted run still leaves data.
 *
 * Cargo runs in `--dir`, the workspace's directory in the checkout, with the toolchain the project
 * pins there, as rustup picks it; each step records which. A run whose first commit does not build
 * stops there.
 *
 *   bun bench/target-growth.ts --repo https://github.com/sharkdp/bat --steps 24
 *   bun bench/target-growth.ts --repo https://github.com/nushell/nushell --commits all --steps 100
 *   bun bench/target-growth.ts --repo https://github.com/openai/codex --dir codex-rs --commits all --steps 50
 */
import { existsSync, mkdirSync, readdirSync, renameSync, statfsSync, writeFileSync } from "node:fs";
import { arch, cpus, platform, release, totalmem } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { parseArgs } from "node:util";

/**
 * 2 added `config.commits`, `changes`, `incrementalBytes` and `stoppedEarly`. 3 added `config.dir`
 * and each step's `rustc`, counts units in Cargo's flat layout too, and stops when the first
 * commit does not build.
 */
export const schemaVersion = 3;

export interface Measurement {
  exitCode: number;
  seconds: number;
  /** Bytes allocated to the profile directory, as `du -sk` counts them. */
  profileBytes: number;
  /** Of those, the bytes in `incremental/`, rustc's incremental compilation caches. */
  incrementalBytes: number;
  /** Units in the profile directory: `build/<package>/<hash>/` or `.fingerprint/<unit>/` directories. */
  units: number;
}

/** What a step changed since the previous step's commit; null for the first step. */
export interface Changes {
  files: number;
  lockfile: boolean;
  /** Changed `Cargo.toml` files. */
  manifests: number;
}

export interface Step {
  step: number;
  commit: string;
  committedAt: string;
  subject: string;
  changes: Changes | null;
  /** `rustc --version` in the workspace: the toolchain the project pinned at this commit. */
  rustc: string;
  plain: Measurement;
  gc: Measurement;
}

export type CommitSelection = "all" | "lockfile";

export interface Config {
  name: string;
  repo: string;
  /** The workspace's directory, relative to the checkout. */
  dir: string;
  commits: CommitSelection;
  steps: number;
  command: string[];
  profile: string;
  keep: number;
  cargo: string;
  cargoGc: string;
  work: string;
  /** Stop before a step when the work directory's disk has less free space than this. */
  minFreeBytes: number;
}

export interface Results {
  schemaVersion: typeof schemaVersion;
  generatedAt: string;
  question: string;
  config: Config;
  provenance: {
    cargoGc: { version: string; commit: string; dirty: boolean };
    cargo: string;
    rustc: string;
    machine: { model: string; cpu: string; cores: number; memoryBytes: number; os: string };
    project: { repo: string; commits: number };
  };
  notes: string[];
  steps: Step[];
  /** Why the run ended before its last commit, if it did. */
  stoppedEarly: string | null;
}

/** How to run, and the directory the results go to, which the results do not record. */
function parseConfig(argv: string[]): { config: Config; resultsDir: string } {
  const { values } = parseArgs({
    args: argv,
    options: {
      repo: { type: "string" },
      name: { type: "string" },
      dir: { type: "string", default: "." },
      commits: { type: "string", default: "lockfile" },
      steps: { type: "string", default: "24" },
      command: { type: "string", default: "build --locked" },
      profile: { type: "string", default: "debug" },
      keep: { type: "string", default: "8" },
      cargo: { type: "string", default: "cargo" },
      "cargo-gc": { type: "string", default: resolve(import.meta.dir, "../target/release/cargo-gc") },
      work: { type: "string", default: "/tmp/cargo-gc-bench" },
      "min-free-gib": { type: "string", default: "10" },
      results: { type: "string", default: resolve(import.meta.dir, "results") },
    },
  });
  if (!values.repo) throw new Error("--repo <git url> is required");
  /** A flag's value: every one but --repo and --name has a default. */
  const flag = (name: keyof typeof values): string => {
    const value = values[name];
    if (typeof value !== "string") throw new Error(`--${name} needs a value`);
    return value;
  };
  const repoName = values.repo.replace(/\.git$/, "").split("/").at(-1);
  if (!repoName) throw new Error(`--repo ${values.repo} names no repository`);
  const positive = (flag: string, text: string) => {
    const value = Number(text);
    if (!Number.isInteger(value) || value < 1) throw new Error(`--${flag} must be a positive integer, not ${text}`);
    return value;
  };
  const commits = values.commits;
  if (commits !== "all" && commits !== "lockfile") throw new Error(`--commits must be all or lockfile, not ${commits}`);
  const config: Config = {
    name: values.name ?? repoName,
    repo: values.repo,
    dir: flag("dir"),
    commits,
    steps: positive("steps", flag("steps")),
    command: flag("command").split(/\s+/).filter(Boolean),
    profile: flag("profile"),
    keep: positive("keep", flag("keep")),
    cargo: flag("cargo"),
    cargoGc: resolve(flag("cargo-gc")),
    work: resolve(flag("work")),
    minFreeBytes: positive("min-free-gib", flag("min-free-gib")) * 2 ** 30,
  };
  return { config, resultsDir: resolve(flag("results")) };
}

function run(command: string[], options: { cwd?: string; env?: Record<string, string> } = {}) {
  const started = performance.now();
  const result = Bun.spawnSync(command, {
    cwd: options.cwd,
    env: { ...process.env, ...options.env },
    stdout: "pipe",
    stderr: "pipe",
  });
  return {
    exitCode: result.exitCode,
    seconds: (performance.now() - started) / 1000,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

function output(command: string[], cwd?: string): string {
  const result = run(command, { cwd });
  if (result.exitCode !== 0) throw new Error(`${command.join(" ")} failed:\n${result.stderr}`);
  return result.stdout.trim();
}

function allocatedBytes(path: string): number {
  if (!existsSync(path)) return 0;
  const kib = Number(output(["du", "-sk", path]).split(/\s+/)[0]);
  if (!Number.isFinite(kib)) throw new Error(`du -sk ${path} printed no size`);
  return kib * 1024;
}

/** Units in either of Cargo's layouts: split (1.100 and newer), or flat with `.fingerprint/`. */
function units(profile: string): number {
  const build = join(profile, "build");
  const split = existsSync(build)
    ? readdirSync(build, { withFileTypes: true })
        .filter((entry) => entry.isDirectory())
        .map((entry) => readdirSync(join(build, entry.name)).filter((name) => /^[0-9a-f]{16}$/.test(name)).length)
        .reduce((sum, count) => sum + count, 0)
    : 0;
  const fingerprints = join(profile, ".fingerprint");
  const flat = existsSync(fingerprints) ? readdirSync(fingerprints).length : 0;
  return split + flat;
}

function freeBytes(path: string): number {
  const stats = statfsSync(path);
  return stats.bavail * stats.bsize;
}

function machine(): Results["provenance"]["machine"] {
  const sysctl = (key: string) => (platform() === "darwin" ? output(["sysctl", "-n", key]) : "");
  return {
    model: sysctl("hw.model"),
    cpu: cpus()[0]?.model ?? "",
    cores: cpus().length,
    memoryBytes: totalmem(),
    os: `${platform()} ${release()} ${arch()}`,
  };
}

function save(file: string, results: Results) {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(`${file}.tmp`, JSON.stringify(results, null, 2) + "\n");
  renameSync(`${file}.tmp`, file);
}

/** One `git log --format=%H%x09%cI%x09%s` line. */
function parseCommit(line: string): { commit: string; committedAt: string; subject: string } {
  const [commit, committedAt, ...subject] = line.split("\t");
  if (!commit || !committedAt) throw new Error(`unexpected git log line: ${line}`);
  return { commit, committedAt, subject: subject.join("\t") };
}

/** The files that differ between two commits, as Changes. */
export function changesBetween(files: string[]): Changes {
  return {
    files: files.length,
    lockfile: files.some((file) => file === "Cargo.lock" || file.endsWith("/Cargo.lock")),
    manifests: files.filter((file) => file === "Cargo.toml" || file.endsWith("/Cargo.toml")).length,
  };
}

function main() {
  const { config, resultsDir } = parseConfig(Bun.argv.slice(2));
  const root = resolve(import.meta.dir, "..");
  const checkout = join(config.work, config.name);
  if (!existsSync(checkout)) output(["git", "clone", "--quiet", config.repo, checkout]);
  const head = output(["git", "rev-parse", "origin/HEAD"], checkout);
  const paths = config.commits === "lockfile" ? ["--", join(config.dir, "Cargo.lock")] : [];
  // `git log -n --reverse` limits first, so these are the latest commits, oldest first.
  const commits = output(
    ["git", "log", "--first-parent", "--reverse", `-n${config.steps}`, "--format=%H%x09%cI%x09%s", head, ...paths],
    checkout,
  )
    .split("\n")
    .map(parseCommit);
  const [first] = commits;
  if (!first) throw new Error(`${config.repo} has no commits to build`);

  const suffix = config.commits === "all" ? "-commits" : "";
  const targets = {
    plain: join(config.work, `${config.name}${suffix}-target-plain`),
    gc: join(config.work, `${config.name}${suffix}-target-gc`),
  };
  for (const target of Object.values(targets)) {
    if (existsSync(target)) throw new Error(`${target} exists; remove it for a fresh run`);
  }
  const logs = join(config.work, `${config.name}${suffix}-logs`);
  mkdirSync(logs, { recursive: true });

  // Plain builds in the clone, cargo gc in a worktree of it, so neither sees what the other's
  // build scripts write into the sources.
  const checkouts = { plain: checkout, gc: join(config.work, `${config.name}${suffix}-checkout-gc`) };
  output(["git", "worktree", "prune"], checkout);
  if (!existsSync(checkouts.gc)) output(["git", "worktree", "add", "--quiet", "--detach", checkouts.gc, first.commit], checkout);
  const workspaces = { plain: join(checkouts.plain, config.dir), gc: join(checkouts.gc, config.dir) };
  const workspace = workspaces.plain;
  // A commit, with the submodules it records, as projects like rustdesk keep crates in them.
  const checkoutAt = (commit: string) => {
    for (const dir of Object.values(checkouts)) {
      output(["git", "checkout", "--quiet", "--detach", "--force", commit], dir);
      output(["git", "submodule", "update", "--quiet", "--init", "--recursive", "--force"], dir);
    }
  };
  // The first commit's toolchain is the run's: rustup installs a pinned one here, untimed.
  checkoutAt(first.commit);
  const rustc = () => output(["rustc", "--version"], workspace);
  rustc();

  const generatedAt = new Date().toISOString();
  const file = join(resultsDir, `${generatedAt.slice(0, 10)}-${config.name}${suffix}.json`);
  const what = config.commits === "all" ? "commits" : "commits that changed Cargo.lock";
  const results: Results = {
    schemaVersion,
    generatedAt,
    question: `How big does ${config.profile}/ get across ${config.name}'s last ${commits.length} ${what}, built one after another, with plain Cargo and with cargo gc?`,
    // The binary relative to this repository, so results name no local home directory.
    config: { ...config, cargoGc: relative(root, config.cargoGc) },
    provenance: {
      cargoGc: {
        version: output([config.cargoGc, "gc", "--version"]),
        commit: output(["git", "rev-parse", "HEAD"], root),
        dirty: output(["git", "status", "--porcelain", "--", "crates", "Cargo.lock"], root) !== "",
      },
      cargo: output([config.cargo, "--version"], workspace),
      rustc: rustc(),
      machine: machine(),
      project: { repo: config.repo, commits: commits.length },
    },
    notes: [
      `Each step checks out the next of the project's last ${commits.length} ${what} on the first-parent history, then runs the command once plain and once through cargo gc, each in its own checkout (a worktree for cargo gc) and target directory, one after the other.`,
      "Changes are the files that differ from the previous step's commit: whether Cargo.lock changed, and how many Cargo.toml files did.",
      "Sizes are allocated bytes (du -sk) of the profile directory and of its incremental/, after the command. Units are build/<package>/<hash>/ directories in Cargo's split layout (1.100 and newer), .fingerprint/<unit>/ ones in its flat layout.",
      "Times are wall-clock seconds of one run each, not repeated; they include compilation and, for cargo gc, its collection.",
      `cargo gc keeps artifacts for ${config.keep} generations after their last use (CARGO_GC_KEEP).`,
    ],
    steps: [],
    stoppedEarly: null,
  };

  let previous: string | null = null;
  for (const [index, { commit, committedAt, subject }] of commits.entries()) {
    const free = freeBytes(config.work);
    if (free < config.minFreeBytes) {
      results.stoppedEarly = `${(free / 2 ** 30).toFixed(1)} GiB free before step ${index + 1}, under the ${config.minFreeBytes / 2 ** 30} GiB minimum`;
      save(file, results);
      console.log(`stopped: ${results.stoppedEarly}`);
      break;
    }
    const changes = previous
      ? changesBetween(output(["git", "diff", "--name-only", previous, commit], checkout).split("\n").filter(Boolean))
      : null;
    checkoutAt(commit);
    const measure = (kind: "plain" | "gc", command: string[]): Measurement => {
      const result = run(command, {
        cwd: workspaces[kind],
        // CARGO is what Cargo sets for a subcommand: the Cargo cargo-gc runs.
        env: {
          CARGO: config.cargo,
          CARGO_TARGET_DIR: targets[kind],
          CARGO_GC_KEEP: String(config.keep),
          CARGO_TERM_COLOR: "never",
        },
      });
      writeFileSync(join(logs, `${String(index + 1).padStart(3, "0")}-${kind}.log`), result.stderr);
      const profile = join(targets[kind], config.profile);
      return {
        exitCode: result.exitCode,
        seconds: result.seconds,
        profileBytes: allocatedBytes(profile),
        incrementalBytes: allocatedBytes(join(profile, "incremental")),
        units: units(profile),
      };
    };
    const toolchain = rustc();
    const plain = measure("plain", [config.cargo, ...config.command]);
    const gc = measure("gc", [config.cargoGc, "gc", ...config.command]);
    results.steps.push({ step: index + 1, commit, committedAt, subject, changes, rustc: toolchain, plain, gc });
    if (index === 0 && plain.exitCode !== 0) {
      results.stoppedEarly = `the first commit does not build: exit ${plain.exitCode}, in ${join(logs, "001-plain.log")}`;
    }
    save(file, results);
    previous = commit;
    const gib = (bytes: number) => (bytes / 2 ** 30).toFixed(2);
    const changed = changes
      ? `${changes.lockfile ? "lock " : ""}${changes.manifests ? `${changes.manifests}toml ` : ""}${changes.files}f`
      : "clean";
    console.log(
      `${index + 1}/${commits.length} ${commit.slice(0, 8)} [${changed}] ${toolchain.split(" ")[1]} ` +
        `plain ${gib(plain.profileBytes)}GiB (inc ${gib(plain.incrementalBytes)}) ${plain.units}u ${plain.seconds.toFixed(1)}s exit ${plain.exitCode} | ` +
        `gc ${gib(gc.profileBytes)}GiB (inc ${gib(gc.incrementalBytes)}) ${gc.units}u ${gc.seconds.toFixed(1)}s exit ${gc.exitCode}  ${subject}`,
    );
    if (results.stoppedEarly) {
      console.log(`stopped: ${results.stoppedEarly}`);
      break;
    }
  }
  console.log(`wrote ${file}`);
}

if (import.meta.main) main();
