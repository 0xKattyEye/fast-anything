import type { View } from './model.js';
import { commandText } from './commands.js';
import { compareLines } from './compare-view.js';
import { renderNoise } from './noise-view.js';
import { amber, bold, ivory, mint, muted, plain, wrap } from './terminal.js';
import { verdict } from './views/check.js';
import { checks } from './views/checks.js';
import { explain, find } from './views/find.js';
import { shortenHome } from './views/format.js';
import { leaks } from './views/leaks.js';
import { page, type Page } from './views/page.js';
import { project } from './views/project.js';
import { regression } from './views/regression.js';
import { resources } from './views/resources.js';
import { scale } from './views/scale.js';

export { age } from './views/format.js';
export { logo } from './terminal.js';
export { help } from './help.js';
export { spinner } from './progress.js';

/** Where a file was written, and what to do next. */
function ending({ v, w, details, guided, add }: Page) {
  if (v.dashboard) add('  ' + bold('Dashboard') + '  ' + muted(plain(shortenHome(v.dashboard.path))));
  else if (v.report) add('  ' + bold('Report') + '  ' + muted(plain(shortenHome(v.report))));
  if (v.profile) add('  ' + bold('Profile') + '  ' + muted(plain(shortenHome(v.profile.path))));
  if (guided || !v.actions?.length) return;
  for (const a of v.actions.slice(0, details || v.found ? 10 : 1)) {
    add('');
    for (const [i, part] of wrap(a.title, w - 9).entries())
      add((i ? '        ' : '  ' + muted('Next  ')) + mint(part));
    // Let the terminal soft-wrap the command. Hard line breaks break copy/paste.
    add('  ' + bold(plain(commandText(a))));
  }
}

export function render(v: View, details = false, guided = false) {
  const p = page(v, details, guided);
  // A few answers arrive as text that is already laid out.
  const text = () => {
    for (const line of (v.message ?? '').split('\n'))
      p.prose(line, 2 + (/^ */.exec(line)?.[0].length ?? 0));
  };
  if (v.plan) checks(p);
  else if (v.explanation) explain(p);
  else if (v.check) verdict(p, v.check);
  else if (v.compare) compareLines(v.compare, p);
  else if (v.noise) renderNoise(v.noise, p, p.w, details);
  else if (v.leaks) leaks(p);
  else if (v.service) text();
  else if (v.regression) {
    if (details) text();
    else regression(p);
  } else if (v.scale) {
    // The answer first, then the table it comes from.
    if (v.summary) p.prose(v.summary, 2, ivory);
    scale(p);
    if (details) find(p);
  } else {
    find(p);
    resources(p);
    if (v.message) text();
    else if (v.summary && !v.found && !v.resources && !v.report)
      p.prose(v.summary, 2, v.outcome === 'needs-input' || v.outcome === 'unclear' ? amber : ivory);
    project(p);
  }
  ending(p);
  // Sections add their own space. Two of them in a row leave one empty line.
  return (p.lines.join('\n') + '\n').replace(/\n{3,}(?=.|$)/g, '\n\n');
}
