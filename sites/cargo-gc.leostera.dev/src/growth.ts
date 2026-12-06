/**
 * The benchmarks the page shows: a build directory as a project's commits are built one after
 * another, with plain Cargo and with cargo gc, on each operating system. Read from bench/results,
 * as bench/target-growth.ts wrote them with `--commits all`. Add a run to PLATFORMS to publish it:
 * bench/README lists every run, and the page and the README show each system's best `SHOWN`.
 */
import nushell from '../../../bench/results/2026-11-27-nushell-commits.json' with { type: 'json' };
import starship from '../../../bench/results/2026-11-28-starship-commits.json' with { type: 'json' };
import delta from '../../../bench/results/2026-11-28-delta-commits.json' with { type: 'json' };
import just from '../../../bench/results/2026-11-27-just-commits.json' with { type: 'json' };
import bat from '../../../bench/results/2026-11-27-bat-commits.json' with { type: 'json' };
import ripgrep from '../../../bench/results/2026-11-28-ripgrep-commits.json' with { type: 'json' };
import fd from '../../../bench/results/2026-11-28-fd-commits.json' with { type: 'json' };
import tauri from '../../../bench/results/2026-11-28-tauri-commits.json' with { type: 'json' };
import uv from '../../../bench/results/2026-11-28-uv-commits.json' with { type: 'json' };
import rustdesk from '../../../bench/results/2026-11-28-rustdesk-commits.json' with { type: 'json' };
import vaultwarden from '../../../bench/results/2026-11-28-vaultwarden-commits.json' with { type: 'json' };
import zed from '../../../bench/results/2026-11-28-zed-commits.json' with { type: 'json' };
import alacritty from '../../../bench/results/2026-11-28-alacritty-commits.json' with { type: 'json' };
import oxc from '../../../bench/results/2026-11-28-oxc-commits.json' with { type: 'json' };
import bevy from '../../../bench/results/2026-11-28-bevy-commits.json' with { type: 'json' };
import meilisearch from '../../../bench/results/2026-11-28-meilisearch-commits.json' with { type: 'json' };
import dioxus from '../../../bench/results/2026-11-28-dioxus-commits.json' with { type: 'json' };
import warp from '../../../bench/results/2026-11-28-warp-commits.json' with { type: 'json' };
import nushellLinux from '../../../bench/results/2026-11-28-nushell-commits-linux.json' with { type: 'json' };
import starshipLinux from '../../../bench/results/2026-11-28-starship-commits-linux.json' with { type: 'json' };
import deltaLinux from '../../../bench/results/2026-11-28-delta-commits-linux.json' with { type: 'json' };
import justLinux from '../../../bench/results/2026-11-28-just-commits-linux.json' with { type: 'json' };
import batLinux from '../../../bench/results/2026-11-28-bat-commits-linux.json' with { type: 'json' };
import ripgrepLinux from '../../../bench/results/2026-11-28-ripgrep-commits-linux.json' with { type: 'json' };
import fdLinux from '../../../bench/results/2026-11-28-fd-commits-linux.json' with { type: 'json' };
import rustdeskLinux from '../../../bench/results/2026-11-28-rustdesk-commits-linux.json' with { type: 'json' };
import oxcLinux from '../../../bench/results/2026-11-28-oxc-commits-linux.json' with { type: 'json' };
import codexLinux from '../../../bench/results/2026-11-28-codex-commits-linux.json' with { type: 'json' };
import deltaWindows from '../../../bench/results/2026-11-28-delta-commits-windows.json' with { type: 'json' };
import batWindows from '../../../bench/results/2026-11-28-bat-commits-windows.json' with { type: 'json' };
import justWindows from '../../../bench/results/2026-11-28-just-commits-windows.json' with { type: 'json' };
import ripgrepWindows from '../../../bench/results/2026-11-28-ripgrep-commits-windows.json' with { type: 'json' };
import fdWindows from '../../../bench/results/2026-11-28-fd-commits-windows.json' with { type: 'json' };
import starshipWindows from '../../../bench/results/2026-11-28-starship-commits-windows.json' with { type: 'json' };

/** How many consecutive commits every published run is shown after. */
export const COMMITS = 50;

/** How many runs of each system the page and the README show: those with the largest savings. */
export const SHOWN = 10;

export type Platform = 'mac' | 'linux' | 'windows';

/** The published runs of each operating system; the page sorts them by plain Cargo's size. */
export const PLATFORMS: {
  id: Platform;
  label: string;
  os: string;
  /** Whether the runs were in a virtual machine, which their results do not record. */
  virtual?: boolean;
  sources: { path: string; json: unknown }[];
}[] = [
  {
    id: 'mac',
    label: 'macOS',
    os: 'darwin',
    sources: [
      { path: 'bench/results/2026-11-27-nushell-commits.json', json: nushell },
      { path: 'bench/results/2026-11-28-starship-commits.json', json: starship },
      { path: 'bench/results/2026-11-28-delta-commits.json', json: delta },
      { path: 'bench/results/2026-11-27-just-commits.json', json: just },
      { path: 'bench/results/2026-11-27-bat-commits.json', json: bat },
      { path: 'bench/results/2026-11-28-ripgrep-commits.json', json: ripgrep },
      { path: 'bench/results/2026-11-28-fd-commits.json', json: fd },
      { path: 'bench/results/2026-11-28-tauri-commits.json', json: tauri },
      { path: 'bench/results/2026-11-28-uv-commits.json', json: uv },
      { path: 'bench/results/2026-11-28-rustdesk-commits.json', json: rustdesk },
      { path: 'bench/results/2026-11-28-vaultwarden-commits.json', json: vaultwarden },
      { path: 'bench/results/2026-11-28-zed-commits.json', json: zed },
      { path: 'bench/results/2026-11-28-alacritty-commits.json', json: alacritty },
      { path: 'bench/results/2026-11-28-oxc-commits.json', json: oxc },
      { path: 'bench/results/2026-11-28-bevy-commits.json', json: bevy },
      { path: 'bench/results/2026-11-28-meilisearch-commits.json', json: meilisearch },
      { path: 'bench/results/2026-11-28-dioxus-commits.json', json: dioxus },
      { path: 'bench/results/2026-11-28-warp-commits.json', json: warp },
    ],
  },
  {
    id: 'linux',
    label: 'Linux',
    os: 'linux',
    sources: [
      { path: 'bench/results/2026-11-28-nushell-commits-linux.json', json: nushellLinux },
      { path: 'bench/results/2026-11-28-starship-commits-linux.json', json: starshipLinux },
      { path: 'bench/results/2026-11-28-delta-commits-linux.json', json: deltaLinux },
      { path: 'bench/results/2026-11-28-just-commits-linux.json', json: justLinux },
      { path: 'bench/results/2026-11-28-bat-commits-linux.json', json: batLinux },
      { path: 'bench/results/2026-11-28-ripgrep-commits-linux.json', json: ripgrepLinux },
      { path: 'bench/results/2026-11-28-fd-commits-linux.json', json: fdLinux },
      { path: 'bench/results/2026-11-28-rustdesk-commits-linux.json', json: rustdeskLinux },
      { path: 'bench/results/2026-11-28-oxc-commits-linux.json', json: oxcLinux },
      { path: 'bench/results/2026-11-28-codex-commits-linux.json', json: codexLinux },
    ],
  },
  {
    id: 'windows',
    label: 'Windows',
    os: 'win32',
    virtual: true,
    sources: [
      { path: 'bench/results/2026-11-28-delta-commits-windows.json', json: deltaWindows },
      { path: 'bench/results/2026-11-28-bat-commits-windows.json', json: batWindows },
      { path: 'bench/results/2026-11-28-just-commits-windows.json', json: justWindows },
      { path: 'bench/results/2026-11-28-ripgrep-commits-windows.json', json: ripgrepWindows },
      { path: 'bench/results/2026-11-28-fd-commits-windows.json', json: fdWindows },
      { path: 'bench/results/2026-11-28-starship-commits-windows.json', json: starshipWindows },
    ],
  },
];

/** Every published run's results, whichever system ran it. */
export const SOURCES = PLATFORMS.flatMap((platform) => platform.sources);

export interface Point {
  step: number;
  commit: string;
  plainBytes: number;
  gcBytes: number;
  plainUnits: number;
  gcUnits: number;
}

export interface Growth {
  /** Where the results are, relative to the repository. */
  source: string;
  project: string;
  repo: string;
  command: string;
  profile: string;
  keep: number;
  cargo: string;
  machine: string;
  /** Logical CPUs, as Node's os module counts them. */
  cores: number;
  /** As Node's os module names it, with the release and architecture: `darwin 25.1.0 arm64`. */
  os: string;
  /** One for each commit shown, the first built from scratch. */
  points: [Point, ...Point[]];
}

/** A JSON object: not null, and not a list. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * The benchmark after its first `commits` steps, or an error naming what is wrong with it: the page
 * shows nothing it cannot read. A commit that failed to build both ways alike, as one whose lock
 * file `--locked` refuses, is a step like any other; one that failed only one way is not.
 */
export function parseGrowth(json: unknown, source: string, commits: number = COMMITS): Growth {
  const fail = (why: string): never => {
    throw new Error(`${source}: ${why}`);
  };
  const object = (value: unknown, what: string): Record<string, unknown> =>
    isRecord(value) ? value : fail(`${what} is not an object`);
  const string = (value: unknown, what: string): string =>
    typeof value === 'string' && value !== '' ? value : fail(`${what} is not a string`);
  const count = (value: unknown, what: string): number =>
    typeof value === 'number' && Number.isInteger(value) && value >= 0 ? value : fail(`${what} is not a count`);

  const results = object(json, 'the results');
  if (results.schemaVersion !== 2 && results.schemaVersion !== 3)
    fail(`schemaVersion ${String(results.schemaVersion)} is not 2 or 3`);
  const config = object(results.config, 'config');
  if (config.commits !== 'all') fail(`it replays ${String(config.commits)} commits, not all of them`);
  const provenance = object(results.provenance, 'provenance');
  const machine = object(provenance.machine, 'provenance.machine');
  const command = Array.isArray(config.command) ? config.command : fail('config.command is not a list');
  const steps: unknown[] = Array.isArray(results.steps) ? results.steps : fail('steps is not a list');
  if (steps.length === 0) fail('there are no steps');
  if (steps.length < commits) fail(`it has ${steps.length} steps, not ${commits}`);
  const [first, ...rest] = steps.slice(0, commits).map((value: unknown, index: number): Point => {
    const step = object(value, `step ${index + 1}`);
    const plain = object(step.plain, `step ${index + 1} plain`);
    const gc = object(step.gc, `step ${index + 1} gc`);
    if (plain.exitCode !== gc.exitCode) fail(`step ${index + 1} failed to build one way only`);
    return {
      step: count(step.step, 'step'),
      commit: string(step.commit, 'commit'),
      plainBytes: count(plain.profileBytes, 'plain.profileBytes'),
      gcBytes: count(gc.profileBytes, 'gc.profileBytes'),
      plainUnits: count(plain.units, 'plain.units'),
      gcUnits: count(gc.units, 'gc.units'),
    };
  });
  const points: [Point, ...Point[]] = first ? [first, ...rest] : fail('there are no steps');
  return {
    source,
    project: string(config.name, 'config.name'),
    repo: string(config.repo, 'config.repo'),
    command: command.map((arg, i) => string(arg, `config.command[${i}]`)).join(' '),
    profile: string(config.profile, 'config.profile'),
    keep: count(config.keep, 'config.keep'),
    cargo: string(provenance.cargo, 'provenance.cargo'),
    machine: string(machine.cpu, 'provenance.machine.cpu'),
    cores: count(machine.cores, 'provenance.machine.cores'),
    os: string(machine.os, 'provenance.machine.os'),
    points,
  };
}

export interface PlatformRuns {
  id: Platform;
  label: string;
  /** Where every run ran, as a reader would say it: `an Apple M4 Pro with 12 CPUs`, and others'. */
  machine: string;
  /** What the page and the README show: the `SHOWN` largest savings, by plain Cargo's size. */
  runs: Growth[];
  /** Every published run, by plain Cargo's size, as bench/README lists them. */
  all: Growth[];
  setup: ReturnType<typeof sharedSetup>;
}

/** A system's runs, or an error if one of them ran on another system. */
export function platformRuns(platform: (typeof PLATFORMS)[number]): PlatformRuns {
  const all = platform.sources
    .map(({ path, json }) => parseGrowth(json, path))
    .sort((a, b) => finalSizes(b).plainBytes - finalSizes(a).plainBytes);
  for (const run of all) {
    if (run.os.split(' ')[0] !== platform.os) throw new Error(`${run.source} ran on ${run.os}, not ${platform.label}`);
  }
  const best = new Set([...all].sort((a, b) => saving(b) - saving(a)).slice(0, SHOWN));
  const runs = all.filter((run) => best.has(run));
  const machine = machinesOf(all, platform.virtual ?? false);
  return { id: platform.id, label: platform.label, machine, runs, all, setup: sharedSetup(all) };
}

/**
 * Where runs ran, as a reader would say it: `an Apple M4 Pro with 12 CPUs`, or with more than one
 * machine, the one most projects ran on first, then each other one with its projects: `an Apple
 * M4 Pro with 12 CPUs, and tauri and uv on an Apple M1 Ultra with 20 CPUs`.
 */
export function machinesOf(runs: Growth[], virtual: boolean): string {
  const projects = new Map<string, string[]>();
  for (const run of runs) {
    const described = virtual
      ? `a virtual machine with ${run.cores} CPUs on an ${run.machine}`
      : `an ${run.machine} with ${run.cores} CPUs`;
    projects.set(described, [...(projects.get(described) ?? []), run.project]);
  }
  const [most, ...others] = [...projects].sort(([a, x], [b, y]) => y.length - x.length || a.localeCompare(b));
  if (!most) return '';
  const and = (names: string[]) => (names.length < 2 ? names.join('') : `${names.slice(0, -1).join(', ')} and ${names.at(-1)}`);
  return [most[0], ...others.map(([described, names]) => `${and(names)} on ${described}`)].join(', and ');
}

export const platforms = PLATFORMS.map(platformRuns);

/**
 * What every published run shares, so one caption describes them all; an error if they differ.
 * The Cargo command may differ: a project that needs another one, as dioxus needs `--workspace`,
 * says why in bench/README, and each run records its own.
 */
export function sharedSetup(runs: Growth[]): { steps: number; profile: string; keep: number } {
  const [first, ...rest] = runs;
  if (!first) throw new Error('no benchmark runs to show');
  const setup = { steps: first.points.length, profile: first.profile, keep: first.keep };
  for (const run of rest) {
    const other = { steps: run.points.length, profile: run.profile, keep: run.keep };
    if (JSON.stringify(other) !== JSON.stringify(setup))
      throw new Error(`${run.source} was run differently from ${first.source}`);
  }
  return setup;
}


/**
 * The sizes after the last commit shown, and the clean build's: plain Cargo's build directory after
 * the first commit, built from scratch.
 */
export function finalSizes(run: Growth): { cleanBytes: number; plainBytes: number; gcBytes: number } {
  const [clean] = run.points;
  const last = run.points.at(-1) ?? clean;
  return { cleanBytes: clean.plainBytes, plainBytes: last.plainBytes, gcBytes: last.gcBytes };
}

/** Whether cargo gc's build directory ended nearer the clean build's size than plain Cargo's. */
export function staysNearClean(run: Growth): boolean {
  const { cleanBytes, plainBytes, gcBytes } = finalSizes(run);
  return gcBytes - cleanBytes < plainBytes - gcBytes;
}

/** The fraction of the plain build directory that cargo gc saved after the last commit shown. */
export function saving(run: Growth): number {
  const { plainBytes, gcBytes } = finalSizes(run);
  return plainBytes === 0 ? 0 : (plainBytes - gcBytes) / plainBytes;
}

/** The saving as the tables show it, in percent with one decimal: `82.2%`, never `-0.0%`. */
export function percentLess(run: Growth): string {
  const percent = saving(run) * 100;
  return `${Math.abs(percent) < 0.05 ? '0.0' : percent.toFixed(1)}%`;
}

export function gib(bytes: number): string {
  return `${(bytes / 2 ** 30).toFixed(1)} GiB`;
}

/** The largest saving in whole percent, rounded down so it never overstates. */
export function largestSaving(runs: Growth[]): number {
  return runs.length === 0 ? 0 : Math.floor(Math.max(...runs.map(saving)) * 100);
}

/** The README's results: a table per system, sizes only. bench/README has the rest. */
export function readmeTables(systems: PlatformRuns[]): string {
  return systems.map(({ label, runs }) => `**${label}**\n\n${resultsTable(runs, null)}`).join('\n\n');
}

/** bench/README's results: every run, with the machines and each run's data. */
export function benchTables(systems: PlatformRuns[]): string {
  return systems
    .map(({ label, machine, all }) => `**${label}**, on ${machine}:\n\n${resultsTable(all, 'bench/')}`)
    .join('\n\n');
}

/** With `dataFrom`, a column links each run's data, relative to that directory of the repository. */
function resultsTable(runs: Growth[], dataFrom: string | null): string {
  const rows = runs.map((run) => {
    const { cleanBytes, plainBytes, gcBytes } = finalSizes(run);
    const sizes = `| [${run.project}](${run.repo}) | ${gib(cleanBytes)} | ${gib(plainBytes)} | ${gib(gcBytes)} | ${percentLess(run)} |`;
    return dataFrom === null ? sizes : `${sizes} [data](${relative(dataFrom, run.source)}) |`;
  });
  const head = `| Project | First build | \`cargo build\` | \`cargo gc build\` | Less |`;
  return (
    dataFrom === null ? [head, '|---|--:|--:|--:|--:|', ...rows] : [`${head} |`, '|---|--:|--:|--:|--:|---|', ...rows]
  ).join('\n');
}

function relative(dir: string, source: string): string {
  if (!source.startsWith(dir)) throw new Error(`${source} is not under ${dir}`);
  return source.slice(dir.length);
}
