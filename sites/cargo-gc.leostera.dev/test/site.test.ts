import { expect, test } from 'bun:test';
import { readFile } from 'node:fs/promises';
import { diskTable } from '../src/disk.ts';
import {
  benchTables,
  COMMITS,
  finalSizes,
  gib,
  largestSaving,
  machinesOf,
  parseGrowth,
  PLATFORMS,
  platformRuns,
  platforms,
  readmeTables,
  saving,
  sharedSetup,
  SHOWN,
  SOURCES,
  staysNearClean,
  type Growth,
} from '../src/growth.ts';
import { description, TAGLINE } from '../src/landing.ts';
import { favicon } from '../src/mark.ts';
import { brewInstall, brewTap, installCommand, mainInstall, onboardPrompt, RELEASES, scoopBucket, scoopInstall } from '../src/onboarding.ts';
import { handle } from '../src/worker.ts';

/** `value`, or a failed test naming what is missing. */
function present<T>(value: T | null | undefined, what: string): T {
  if (value === null || value === undefined) throw new Error(`${what} is missing`);
  return value;
}
/** The worker's answer to a request it serves. */
const served = (request: Request) => present(handle(request), `the worker's answer to ${request.method} ${request.url}`);

const repoFile = (path: string) => readFile(new URL(`../../../${path}`, import.meta.url), 'utf8');
const firstSource = present(SOURCES[0], 'a published run');
const results = JSON.parse(await repoFile(firstSource.path));
const page = await served(new Request('https://x/')).text();
const mac = present(platforms.find((p) => p.id === 'mac'), 'the macOS runs');
const macRun = present(mac.runs[0], 'a macOS run');
/** A system's table, as the page has it. */
const figure = (id: string) =>
  present(page.slice(page.indexOf(`<figure class="disk-chart" data-platform="${id}"`)).split('</figure>')[0], `the ${id} table`);

test('the page onboards an agent from llms.txt and copies a real install command', async () => {
  const response = served(new Request('https://cargo-gc.leostera.dev/'));
  expect(response.headers.get('content-type')).toContain('text/html');
  expect(response.headers.get('content-security-policy')).toContain("script-src 'self'");
  const page = await response.text();
  expect(page).toContain('<h1 id="title">cargo-gc</h1>');
  expect(onboardPrompt).toContain('https://cargo-gc.leostera.dev/llms.txt');
  expect(page).toContain(`data-copy="${onboardPrompt}"`);
  expect(installCommand).toBe('cargo install cargo-gc --locked');
  expect(mainInstall).toBe('cargo install --git https://github.com/leostera/cargo-gc --locked');
  expect(page).toContain(`data-copy="${installCommand}"`);
  for (const agent of ['claude', 'codex', 'opencode', 'pi']) expect(page).toContain(`/logos/${agent}.svg`);
  // The page's script and styles are files, as the content security policy requires.
  expect(page).not.toMatch(/<script>|<style>| style="/);
});

test('each system has a chart, and every one of its runs is a project, with its sizes and saving', () => {
  expect(platforms.map((p) => p.label)).toEqual(['macOS', 'Linux', 'Windows']);
  for (const system of platforms) {
    const table = figure(system.id);
    const projects = [...table.matchAll(/<section class="project">\s*<div class="project-heading">\s*<h3><a href="([^"]+)">/g)].map((m) => m[1]);
    expect(projects).toEqual(system.runs.map((run) => run.repo));
    for (const run of system.runs) {
      const { plainBytes, gcBytes } = finalSizes(run);
      const project = present(
        table.slice(table.indexOf(`<a href="${run.repo}">${run.project}</a>`)).split('</section>')[0],
        `${run.project}'s row`,
      );
      const percent = saving(run) * 100;
      expect(project).toContain(
        Math.abs(percent) < 0.05
          ? '<span class="none">no saving</span>'
          : percent > 0
            ? `<span class="less">${percent.toFixed(1)}% less</span>`
            : `<span class="more">${(-percent).toFixed(1)}% more</span>`,
      );
      expect(project).toMatch(new RegExp(`<div class="bar-row plain"><code>cargo build</code><svg[^]*?</svg><span>${gib(plainBytes)}</span></div>`));
      expect(project).toMatch(new RegExp(`<div class="bar-row gc"><code>cargo gc build</code><svg[^]*?</svg><span>${gib(gcBytes)}</span></div>`));
    }
    expect(table).toContain(`${system.label}, after ${system.setup.steps} builds`);
    expect(table).not.toContain('first build');
    // How the runs were made is in bench/README, which the caption links; the page has no footnote.
    expect(table).not.toContain('footnote');
    for (const { machine, cores } of system.runs) {
      expect(system.machine).toContain(
        system.id === 'windows' ? `a virtual machine with ${cores} CPUs on an ${machine}` : `an ${machine} with ${cores} CPUs`,
      );
    }
    // Largest build directory first.
    const sizes = system.runs.map((run) => finalSizes(run).plainBytes);
    expect(sizes).toEqual([...sizes].sort((a, b) => b - a));
  }
});

test('without its script the page shows macOS; the switch says which system each saving is from', () => {
  expect(page.match(/<figure class="disk-chart" data-platform="[a-z]+">/g)).toEqual([
    '<figure class="disk-chart" data-platform="mac">',
  ]);
  for (const system of platforms) {
    expect(page).toContain(
      `<button type="button" data-platform="${system.id}" data-saving="${largestSaving(system.runs)}" aria-label="${system.label}" title="${system.label}" aria-pressed="${system === mac}">`,
    );
  }
  expect(page).toContain(`<p class="tagline">${TAGLINE}</p>`);
  expect(page).toContain(`<p class="description">${description(`<span class="saving">${largestSaving(mac.runs)}</span>`)}</p>`);
  expect(description('89')).toBe(
    'With cargo-gc, your agents can continuously build your cargo projects and use up to 89% less space on disk. Imagine all the builds you could now run!',
  );
});

test("the README names every run whose target/ did not stay nearer a clean build than plain Cargo's", async () => {
  const readme = await repoFile('README.md');
  const saves = readme.slice(readme.indexOf('## How much it saves'), readme.indexOf('## Use'));
  const after = saves.slice(saves.indexOf('<!-- /results -->'));
  const runs = platforms.flatMap((p) => p.runs);
  const grew = [...new Set(runs.filter((run) => !staysNearClean(run)).map((run) => run.project))];
  expect(grew.length).toBeLessThan(runs.length / 2); // the README's "in most projects"
  for (const project of grew) expect([project, after.includes(project)]).toEqual([project, true]);
});

test('the headline saving is the largest, rounded down, and a run from another system is refused', () => {
  const run = (plainBytes: number, gcBytes: number): Growth => ({
    ...macRun,
    points: [{ ...macRun.points[0], plainBytes, gcBytes }],
  });
  expect(largestSaving([run(1000, 432), run(1000, 900)])).toBe(56); // 56.8% never reads as 57%
  expect(largestSaving([])).toBe(0);
  const first = firstSource;
  expect(() => platformRuns({ ...present(PLATFORMS[1], 'the Linux platform'), sources: [first] })).toThrow(
    `${first.path} ran on ${parseGrowth(first.json, first.path).os}, not Linux`,
  );
});

test('links preview with the card in public/og.png', async () => {
  expect(page).toContain('<meta property="og:image" content="https://cargo-gc.leostera.dev/og.png">');
  expect(page).toContain('<meta name="twitter:card" content="summary_large_image">');
  const png = await readFile(new URL('../public/og.png', import.meta.url));
  expect([...png.subarray(1, 4)].map((c) => String.fromCharCode(c)).join('')).toBe('PNG');
  expect(png.readUInt32BE(16)).toBe(1200);
  expect(png.readUInt32BE(20)).toBe(630);
});

test('the favicon is the mark, and the switch has its icons', async () => {
  expect(await repoFile('sites/cargo-gc.leostera.dev/public/favicon.svg')).toBe(favicon());
  for (const icon of ['apple', 'linux', 'windows', 'github']) {
    expect(await repoFile(`sites/cargo-gc.leostera.dev/public/${icon}.svg`)).toContain('<svg');
  }
  expect(page).toContain('<img src="/github.svg"');
  // The animated mark is drawn in the page, as the CSS animates its parts.
  for (const part of ['mark-box', 'mark-face happy', 'mark-face strain', 'mark-face relief', 'mark-puff left', 'mark-glint']) {
    expect(page).toContain(`class="${part}"`);
  }
});

test('bars are relative to plain Cargo, and a run that grew is shown as more, filling its bar', () => {
  const run = (cleanBytes: number, plainBytes: number, gcBytes: number): Growth => ({
    ...macRun,
    points: [
      { ...macRun.points[0], plainBytes: cleanBytes },
      { ...macRun.points[0], plainBytes, gcBytes },
    ],
  });
  const caption = { heading: 'Disk use', note: 'n', href: '/' };
  const html = diskTable([run(200, 1000, 250)], caption);
  expect(html).toContain('<rect class="bar plain" width="100.00"');
  expect(html).toContain('<rect class="bar gc" width="25.00"');
  expect(html).toContain('<span class="less">75.0% less</span>');
  const grew = diskTable([run(200, 1000, 250), run(200, 1000, 1100)], caption);
  expect(grew).toContain('<span class="more">10.0% more</span>');
  // A saving that rounds to 0.0% either way is none, not "0.0% more".
  expect(diskTable([run(200, 1000, 1000.4)], caption)).toContain('<span class="none">no saving</span>');
  // The run that grew fills its bar, and every bar is to the same scale.
  expect([...grew.matchAll(/<rect class="bar (\w+)" width="([\d.]+)"/g)].map((m) => `${m[1]} ${m[2]}`)).toEqual([
    'plain 90.91', 'gc 22.73', 'plain 90.91', 'gc 100.00',
  ]);
  expect(staysNearClean(run(200, 1000, 599))).toBe(true);
  expect(staysNearClean(run(200, 1000, 600))).toBe(false);
});

test('results the page cannot trust are refused, not drawn', () => {
  const path = firstSource.path;
  expect(() => parseGrowth({ ...results, schemaVersion: 1 }, path)).toThrow('schemaVersion 1');
  expect(() => parseGrowth({ ...results, config: { ...results.config, commits: 'lockfile' } }, path)).toThrow(
    'replays lockfile commits',
  );
  expect(() => parseGrowth({ ...results, steps: [] }, path)).toThrow('no steps');
  expect(() => parseGrowth({ ...results, steps: results.steps.slice(0, 3) }, path, 4)).toThrow('3 steps, not 4');
  const failed = structuredClone(results);
  failed.steps[3].plain.exitCode = 0;
  failed.steps[3].gc.exitCode = 101;
  expect(() => parseGrowth(failed, path)).toThrow(`${path}: step 4 failed to build one way only`);
  // A commit neither could build, like one whose lock file --locked refuses, is still a step.
  failed.steps[3].plain.exitCode = 101;
  expect(parseGrowth(failed, path).points).toHaveLength(COMMITS);
  const broken = structuredClone(results);
  broken.steps[0].plain.profileBytes = 'lots';
  expect(() => parseGrowth(broken, path)).toThrow('plain.profileBytes');
});

test("the page and the README show each system's largest savings; bench/README lists every run", async () => {
  const bench = await repoFile('bench/README.md');
  for (const system of platforms) {
    expect(system.runs.length).toBe(Math.min(SHOWN, system.all.length));
    const worstShown = Math.min(...system.runs.map(saving));
    for (const run of system.all.filter((run) => !system.runs.includes(run))) expect(saving(run)).toBeLessThanOrEqual(worstShown);
    for (const run of system.all) expect(bench).toContain(`[data](${run.source.replace('bench/', '')})`);
  }
  expect(mac.all.length).toBeGreaterThan(SHOWN);
});

test('runs that one caption cannot describe are refused', () => {
  const base = macRun;
  expect(() => sharedSetup([base, { ...base, source: 'other.json', keep: base.keep + 1 }])).toThrow(
    'other.json was run differently',
  );
  expect(() => sharedSetup([])).toThrow('no benchmark runs');
  // Another Cargo command is fine: bench/README says why a project needs it.
  expect(sharedSetup([base, { ...base, source: 'other.json', command: 'build --locked --workspace' }]).keep).toBe(base.keep);
});

test('a caption with several machines says which projects ran on which', () => {
  const base = macRun;
  const on = (project: string, machine: string, cores: number) => ({ ...base, project, machine, cores });
  const runs = [on('a', 'M4', 12), on('b', 'Ultra', 20), on('c', 'M4', 12), on('d', 'Ultra', 20), on('e', 'M4', 12)];
  expect(machinesOf(runs, false)).toBe('an M4 with 12 CPUs, and b and d on an Ultra with 20 CPUs');
  expect(machinesOf(runs.slice(0, 1), false)).toBe('an M4 with 12 CPUs');
  expect(machinesOf([on('x', 'Zen', 16)], true)).toBe('a virtual machine with 16 CPUs on an Zen');
  expect(machinesOf([], false)).toBe('');
});

test('llms.txt tells an agent how to check, install, set up and use cargo-gc', async () => {
  const response = served(new Request('https://x/llms.txt'));
  expect(response.headers.get('content-type')).toContain('text/plain');
  const text = await response.text();
  for (const section of ['## Check', '## Install', '## Set up', '## Use']) expect(text).toContain(section);
  expect(text).toContain(installCommand);
  expect(text).toContain(brewTap);
  expect(text).toContain(brewInstall);
  expect(text).toContain('cargo gc --unused --dry-run');
  expect(text).toContain('cargo gc +nightly build');
  expect(text).toContain('uses: leostera/cargo-gc@main');
  // The skill's front matter is for skill loaders, not for this page.
  expect(text).not.toContain('description: Run Cargo commands through cargo gc');
  expect(text).not.toContain('/Users/');
});

test('only GET and HEAD reach the pages, and assets fall through', async () => {
  expect(served(new Request('https://x/', { method: 'POST' })).status).toBe(405);
  const head = served(new Request('https://x/llms.txt', { method: 'HEAD' }));
  expect(head.status).toBe(200);
  expect(await head.text()).toBe('');
  expect(handle(new Request('https://x/site.css'))).toBeNull();
});

test('the README and bench/README have the results tables the data gives (bun run readme-table)', async () => {
  expect(await repoFile('README.md')).toContain(readmeTables(platforms));
  const bench = await repoFile('bench/README.md');
  expect(bench).toContain(benchTables(platforms));
  for (const system of platforms) expect(bench).toContain(`**${system.label}**, on ${system.machine}:`);
  // Links are relative to bench/, where bench/README.md is.
  expect(bench).toContain('[data](results/2026-11-28-tauri-commits.json)');
});

test("the README leads like the site: its tagline, its pitch at any system's largest saving, then tauri's run", async () => {
  const [, tagline, pitch, proof] = (await repoFile('README.md')).split('\n\n').map((p) => p.replace(/\s+/g, ' '));
  expect(present(tagline, "the README's tagline").replaceAll('`', '')).toBe(`${TAGLINE}.`);
  const largest = Math.max(...platforms.map((system) => largestSaving(system.runs)));
  expect(pitch).toBe(description(String(largest)));
  const tauri = present(mac.runs.find((run) => run.project === 'tauri'), "tauri's run");
  const { plainBytes, gcBytes } = finalSizes(tauri);
  expect(proof).toContain(`after tauri's last ${COMMITS} commits on macOS, its \`target/debug\` was ${gib(gcBytes)} instead of ${gib(plainBytes)}.`);
  // The site's onboarding prompt, first under Install.
  expect(await repoFile('README.md')).toContain(`## Install\n\nAsk your coding agent to set it up:\n\n\`\`\`\n${onboardPrompt}\n\`\`\``);
});

test('the README and llms.txt install with what Formula/cargo-gc.rb and bucket/cargo-gc.json provide', async () => {
  const readme = await repoFile('README.md');
  const llms = await served(new Request('https://x/llms.txt')).text();
  const formula = await repoFile('Formula/cargo-gc.rb');
  const manifest = JSON.parse(await repoFile('bucket/cargo-gc.json'));
  for (const text of [readme, llms]) {
    for (const command of [brewTap, brewInstall, scoopBucket, scoopInstall, installCommand, mainInstall]) expect(text).toContain(command);
    expect(text).toContain(RELEASES);
  }
  // --HEAD is right only while the formula has no stable release to install.
  expect(formula).toContain('head "https://github.com/leostera/cargo-gc.git"');
  expect(formula.includes('sha256 ')).toBe(!brewInstall.includes('--HEAD'));
  // The formula and the manifest install the same release, from its archives.
  const version = present(formula.match(/^  version "([^"]+)"$/m)?.[1], "the formula's version");
  expect(manifest.version).toBe(version);
  expect(manifest.architecture['64bit'].url).toBe(`${RELEASES}/download/v${version}/cargo-gc-v${version}-x86_64-pc-windows-msvc.zip`);
  expect(manifest.bin).toBe('cargo-gc.exe');
  // `scoop install <bucket>/<app>`: the bucket added above, and bucket/cargo-gc.json's app.
  expect(scoopInstall).toBe(`scoop install ${scoopBucket.split(' ')[3]}/cargo-gc`);
});

test('the README and skill show the action with inputs it has', async () => {
  const action = await repoFile('action.yml');
  for (const input of ['cache-target', 'target-dir', 'cache-key', 'keep', 'max-size']) {
    expect(action).toContain(`\n  ${input}:\n`);
  }
  for (const doc of [await repoFile('README.md'), await repoFile('skills/cargo-gc/SKILL.md')]) {
    expect(doc).toContain('uses: leostera/cargo-gc@main');
    for (const [, input] of doc.matchAll(/^\s{4}([a-z-]+): /gm)) expect(action).toContain(`\n  ${input}:\n`);
  }
});
