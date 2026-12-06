import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { compiled } from "./compiled";

const cargoGc = process.env.CARGO_GC_BIN ?? resolve(import.meta.dir, "../target/debug/cargo-gc");
const git = { GIT_AUTHOR_NAME: "bench", GIT_AUTHOR_EMAIL: "bench@example.com", GIT_COMMITTER_NAME: "bench", GIT_COMMITTER_EMAIL: "bench@example.com" };

function run(command: string[], cwd: string) {
  const result = Bun.spawnSync(command, { cwd, env: { ...process.env, ...git }, stdout: "pipe", stderr: "pipe" });
  if (result.exitCode !== 0) throw new Error(`${command.join(" ")} failed:\n${result.stderr.toString()}`);
  return result.stdout.toString();
}

// rustdesk's build script writes src/version.rs into its sources on every run. Sharing one checkout,
// the build that ran second rewrote it, and the next step's other build compiled the crate again.
test("a build script that writes into the sources makes neither build compile more than the other", () => {
  const dir = mkdtempSync(join(tmpdir(), "target-growth-"));
  try {
    const project = join(dir, "stamp");
    run(["git", "init", "--quiet", "--initial-branch", "main", project], dir);
    writeFileSync(join(project, "Cargo.toml"), '[package]\nname = "stamp"\nversion = "0.1.0"\nedition = "2021"\n');
    writeFileSync(
      join(project, "build.rs"),
      'fn main() {\n    println!("cargo:rerun-if-changed=build.rs");\n    std::fs::write("src/stamp.rs", "const STAMP: u8 = 1;\\n").unwrap();\n}\n',
    );
    run(["mkdir", "src"], project);
    writeFileSync(join(project, "src/main.rs"), 'include!("stamp.rs");\n\nfn main() {\n    println!("{STAMP}");\n}\n');
    writeFileSync(join(project, ".gitignore"), "/target\n/src/stamp.rs\n");
    run(["cargo", "generate-lockfile", "--offline"], project);
    run(["git", "add", "."], project);
    run(["git", "commit", "--quiet", "-m", "stamp"], project);
    writeFileSync(join(project, "README.md"), "Prints its stamp.\n");
    run(["git", "add", "."], project);
    run(["git", "commit", "--quiet", "-m", "readme"], project);

    const work = join(dir, "work");
    const results = join(dir, "results");
    run(
      ["bun", resolve(import.meta.dir, "target-growth.ts"), "--repo", project, "--commits", "all", "--steps", "2", "--cargo", "cargo", "--cargo-gc", cargoGc, "--work", work, "--results", results, "--min-free-gib", "1"],
      dir,
    );

    const [file] = readdirSync(results);
    if (!file) throw new Error(`${results} has no results`);
    const steps = JSON.parse(readFileSync(join(results, file), "utf8")).steps;
    expect(steps.map((s: { plain: { exitCode: number }; gc: { exitCode: number } }) => [s.plain.exitCode, s.gc.exitCode])).toEqual([[0, 0], [0, 0]]);
    const logs = join(work, "stamp-commits-logs");
    const crates = (step: string, kind: string) => compiled(readFileSync(join(logs, `${step}-${kind}.log`), "utf8"));
    expect(["001", "002"].map((step) => [crates(step, "plain"), crates(step, "gc")])).toEqual([
      [["stamp v0.1.0"], ["stamp v0.1.0"]],
      [[], []],
    ]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}, 120_000);
