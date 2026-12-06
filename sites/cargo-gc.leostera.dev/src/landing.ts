/** The page: what cargo-gc does, onboarding an agent, and the benchmark of each system. */
import { diskTable } from './disk.ts';
import { largestSaving, platforms } from './growth.ts';
import { esc } from './html.ts';
import { animatedMark } from './mark.ts';
import { installCommand, onboardPrompt, REPO, SITE } from './onboarding.ts';

const AGENTS = ['claude', 'codex', 'opencode', 'pi'];


export const TAGLINE = 'Autocompactable ./target dir for cargo projects';

/** The page opens on macOS until site.js finds the visitor's system. */
const [first] = platforms;
if (!first) throw new Error('there are no systems to show');
/** A system's largest saving, which the pitch quotes. */
const saving = (id: string) => {
  const system = platforms.find((p) => p.id === id);
  if (!system) throw new Error(`there is no system ${id}`);
  return largestSaving(system.runs);
};
/** The pitch, with the saving as given: a number, or the HTML site.js updates. */
export const description = (percent: string) =>
  `With cargo-gc, your agents can continuously build your cargo projects and use up to ${percent}% less space on disk. Imagine all the builds you could now run!`;

const ICONS: Record<string, string> = { mac: 'apple', linux: 'linux', windows: 'windows' };

const platformSwitch = `<div class="platform-switch" role="group" aria-label="Operating system">
    ${platforms
      .map(
        (p) =>
          `<button type="button" data-platform="${p.id}" data-saving="${saving(p.id)}" aria-label="${esc(p.label)}" title="${esc(p.label)}" aria-pressed="${p === first}"><img src="/${ICONS[p.id]}.svg" width="20" height="20" alt=""></button>`,
      )
      .join('\n    ')}
  </div>`;

const tables = platforms
  .map((p) =>
    diskTable(
      p.runs,
      {
        heading: 'Disk use',
        note: `${p.label}, after ${p.setup.steps} builds`,
        href: `${REPO}/blob/main/bench/README.md`,
      },
      { platform: p.id, hidden: p !== first },
    ),
  )
  .join('\n  ');

export const landing = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="theme-color" content="#f6f4ee">
<meta name="description" content="${esc(description(String(saving(first.id))))}">
<meta property="og:title" content="cargo-gc: ${esc(TAGLINE)}">
<meta property="og:description" content="${esc(description(String(saving(first.id))))}">
<meta property="og:type" content="website">
<meta property="og:url" content="${SITE}/">
<meta property="og:image" content="${SITE}/og.png">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" type="image/svg+xml" href="/favicon.svg">
<link rel="stylesheet" href="/site.css">
<script src="/site.js" defer></script>
<title>cargo-gc: ${esc(TAGLINE)}</title>
</head>
<body>
<a class="github-link" href="${REPO}" aria-label="cargo-gc on GitHub" title="cargo-gc on GitHub"><img src="/github.svg" width="24" height="24" alt=""></a>
<div class="page">
<main>
  <section class="hero" aria-labelledby="title">
    ${animatedMark(80)}
    <h1 id="title">cargo-gc</h1>
    <p class="tagline">${esc(TAGLINE)}</p>
    <p class="description">${description(`<span class="saving">${saving(first.id)}</span>`)}</p>
    <div class="onboard-action">
      <button class="onboard" type="button" data-copy="${esc(onboardPrompt)}" data-copied="Setup prompt copied: paste it into your agent">
        <span>Set it up with your agent</span><span class="marks">${AGENTS.map((a) => `<img src="/logos/${a}.svg" width="22" height="22" alt="">`).join('')}</span>
      </button>
      <p class="copy-toast" role="status" hidden></p>
    </div>
    <p class="install">or install it yourself: <button class="install-command" type="button" title="Copy the install command" data-copy="${esc(installCommand)}" data-copied="Install command copied"><code>${installCommand
      .split(' ')
      .map((word) => `<span>${esc(word)}</span>`)
      .join(' ')}</code></button></p>
  </section>
  <section class="benchmarks" aria-label="Disk use on each operating system">
  ${platformSwitch}
  ${tables}
  </section>
</main>
<footer>made with &lt;3 by <a href="https://github.com/leostera">@leostera</a> at <a href="https://cloudflare.com">@cloudflare</a></footer>
</div>
</body>
</html>`;
