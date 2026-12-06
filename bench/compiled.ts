#!/usr/bin/env bun
/**
 * Whether cargo gc made any build compile more: for each step of a target-growth.ts run, the
 * crates Cargo compiled plain and through cargo gc, from the `Compiling` lines of their logs.
 * Also whether cargo gc warned at any step: a warning such as "Cargo's log named no units"
 * means it collected nothing there, so the run does not measure it.
 *
 *   bun bench/compiled.ts <work>/<project>-commits-logs
 *
 * Prints a line per step that differs or warned and a total, and exits 1 if any did.
 */
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

/** Code-unit order, the same on every machine, unlike `localeCompare`. */
const byCodeUnit = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

/** What the first group of each match captured. */
function captured(matches: IterableIterator<RegExpMatchArray>): string[] {
  return [...matches].flatMap((match) => (match[1] === undefined ? [] : [match[1]]));
}

/** The `<name> v<version>` of every `Compiling` line, sorted; colors and progress bars removed. */
export function compiled(log: string): string[] {
  const text = log.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "");
  return captured(text.matchAll(/Compiling (\S+ v\S+)/g)).sort(byCodeUnit);
}

/** cargo-gc's warnings in a log, colors removed: `warning: cargo-gc: ...` lines. */
export function warnings(log: string): string[] {
  const text = log.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "");
  return captured(text.matchAll(/^warning: cargo-gc: (.*)$/gm));
}

function main() {
  const dir = Bun.argv[2];
  if (!dir) throw new Error("usage: bun bench/compiled.ts <logs dir>");
  const steps = [...new Set(readdirSync(dir).map((file) => file.slice(0, 3)))].sort(byCodeUnit);
  let total = 0;
  const differ: string[] = [];
  const warnedSteps: string[] = [];
  for (const step of steps) {
    const plain = compiled(readFileSync(join(dir, `${step}-plain.log`), "utf8"));
    const gc = compiled(readFileSync(join(dir, `${step}-gc.log`), "utf8"));
    total += plain.length;
    if (plain.join("\n") !== gc.join("\n")) {
      differ.push(step);
      console.log(`step ${Number(step)}: plain compiled ${plain.length}, through cargo gc ${gc.length}`);
    }
    const warned = warnings(readFileSync(join(dir, `${step}-gc.log`), "utf8"));
    if (warned.length > 0) {
      warnedSteps.push(step);
      console.log(`step ${Number(step)}: cargo gc warned: ${warned.join("; ")}`);
    }
  }
  console.log(
    `${steps.length} steps, ${total} crates compiled plain, ${differ.length} steps differ, cargo gc warned at ${warnedSteps.length}`,
  );
  process.exitCode = differ.length === 0 && warnedSteps.length === 0 ? 0 : 1;
}

if (import.meta.main) main();
