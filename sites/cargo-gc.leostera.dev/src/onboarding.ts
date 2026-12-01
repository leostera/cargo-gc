/** What an agent reads to set cargo-gc up: /llms.txt, and the prompt that points at it. */
import skill from '../../../skills/cargo-gc/SKILL.md?raw';

export const SITE = 'https://cargo-gc.leostera.dev';
export const REPO = 'https://github.com/leostera/cargo-gc';
export const installCommand = 'cargo install cargo-gc --locked';
export const mainInstall = `cargo install --git ${REPO} --locked`;
export const brewTap = `brew tap leostera/cargo-gc ${REPO}`;
export const brewInstall = 'brew install leostera/cargo-gc/cargo-gc';
export const scoopBucket = `scoop bucket add cargo-gc ${REPO}`;
export const scoopInstall = 'scoop install cargo-gc/cargo-gc';
export const RELEASES = `${REPO}/releases`;

export const onboardPrompt = `Read ${SITE}/llms.txt and set me up with cargo-gc.`;

/** The skill without its front matter, which only skill loaders read. */
const skillBody = skill.replace(/^---\n[\s\S]*?\n---\n+/, '');

export const onboarding = `# cargo-gc

> Autocompactable \`./target\` dir for Cargo projects: it stays near the size of a clean build. \`cargo gc <command>\` runs any Cargo command unchanged, then removes what the current \`Cargo.lock\` and toolchain cannot use, and what no recent generation of builds used, so \`target/\` stops growing with every commit you build. Nothing is rebuilt that Cargo would not rebuild anyway. macOS, Linux and Windows.

Source and full docs: ${REPO}

You are setting cargo-gc up for the person you work with. Make the smallest change that fits how they already work, and ask before changing their files.

## Check

Run \`cargo gc --version\`. If it prints \`cargo-gc 0.2\` or newer, skip to Set up.

## Install

Choose one. On macOS or Linux, with Homebrew:

\`\`\`sh
${brewTap}
${brewInstall}
cargo gc --version
\`\`\`

On Windows, with Scoop:

\`\`\`sh
${scoopBucket}
${scoopInstall}
cargo gc --version
\`\`\`

Anywhere with Rust 1.89 or newer, from crates.io:

\`\`\`sh
${installCommand}
cargo gc --version
\`\`\`

To build the latest main instead, run \`${mainInstall}\`.

To upgrade, run \`brew upgrade leostera/cargo-gc/cargo-gc\`, \`scoop update cargo-gc\`, or the Cargo command again with \`--force\`. Keep only one installed, so they do not shadow each other on PATH.

Release archives with SHA-256 sums are at ${RELEASES}; do not invent a curl-to-shell installer.

## Set up

With their approval, add this line to the instructions their coding agent reads in every project, such as \`~/.claude/CLAUDE.md\` for Claude Code, \`~/.codex/AGENTS.md\` for Codex or \`~/.pi/agent/AGENTS.md\` for pi, or to one project's \`AGENTS.md\`:

\`\`\`
Run Cargo through cargo gc: \`cargo gc build\`, \`cargo gc test\`, \`cargo gc clippy\`, and so on.
\`\`\`

If your agent supports skills, you can also save the Use section below as a skill named \`cargo-gc\`.

Then offer to reclaim space in the current project. It only ever costs rebuilds: run the Cargo commands the project uses through cargo gc once, show what \`cargo gc --unused --dry-run\` would remove, and run \`cargo gc --unused\` if they agree.

## Use

${skillBody}`;
