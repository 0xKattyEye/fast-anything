import { limitText } from '../limits.js';
import { labels, quantity, targetMetric } from '../measurements.js';
import { sensitivity, replayLabel } from '../meta.js';
import type { Attempt } from '../model.js';
import { amber, bold, coral, ivory, mint, muted, pct, time } from '../terminal.js';
import { difference } from './format.js';
import type { Page } from './page.js';

const speeds = {
  faster: 'Yes',
  'not-faster': 'Not by enough to count',
  slower: 'No, it is slower',
  unknown: 'I cannot tell',
};
const results = { same: 'Yes', changed: 'No', unknown: 'I cannot tell' };

export function verdict(p: Page, a: Attempt) {
  const { details, add, prose, group, fact } = p;
  const v = a.verdict;
  if (!v) return;
  const tone = v.ok ? mint : v.result === 'changed' || v.speed === 'slower' ? coral : amber;
  prose(
    (v.ok ? '✓ ' : v.speed === 'unknown' && v.result !== 'changed' ? '? ' : '× ') + v.headline,
    2,
    (s) => bold(tone(s)),
  );
  add('');
  const t = a.result?.timing;
  const metric = targetMetric(t);
  fact(
    metric ? 'Improved?' : 'Faster?',
    speeds[v.speed],
    v.speed === 'faster' ? mint : v.speed === 'slower' ? coral : amber,
  );
  fact(
    'Still right?',
    results[v.result],
    v.result === 'same' ? mint : v.result === 'changed' ? coral : amber,
  );
  if (t) {
    fact(
      'Time',
      time(t.before) + ' → ' + time(t.after) + '   ' + difference(t.before, t.after, time),
      ivory,
    );
    if (metric) {
      const m = t.resources?.[metric];
      if (m) fact(labels[metric], quantity(m.before, m.unit) + ' → ' + quantity(m.after, m.unit), ivory);
    }
    if (!v.ok || details)
      fact('Range', t.low.toFixed(2) + '× to ' + t.high.toFixed(2) + '×, noise ' + pct(t.noise), muted);
  }
  if (!v.ok) prose(v.reason, 2, ivory);
  if (v.next) prose(v.next, 2, muted);
  for (const line of v.warnings) prose(line, 2, amber);
  for (const row of t?.limits?.checks ?? [])
    prose(limitText(row), 2, row.status === 'pass' ? muted : amber);
  group('What was compared');
  if (a.paths)
    fact(
      'Files',
      a.paths.slice(0, details ? 50 : 5).join(', ') +
        (!details && a.paths.length > 5 ? ' and ' + (a.paths.length - 5) + ' more' : ''),
    );
  if (a.functions?.length) fact('Functions', a.functions.slice(0, details ? 50 : 5).join(', '));
  const r = a.result;
  if (r?.replay) {
    fact(
      'Calls',
      replayLabel(r.replay) +
        ', and ' +
        r.replay.caught +
        ' of ' +
        r.replay.mutants +
        ' planted errors caught',
    );
    if (details) for (const line of sensitivity(r.replay)) prose(line, 4, muted);
  }
  if (r?.observed) {
    const { stdout, files, state } = r.observed;
    fact(
      'Output',
      [
        {
          exact: 'everything printed',
          filtered: 'the printed text, without the ignored parts',
          empty: 'nothing printed',
          ignored: 'printed text not compared',
        }[stdout],
        files ? files + (files === 1 ? ' file' : ' files') : '',
        state ? state + ' values saved as state' : '',
      ]
        .filter(Boolean)
        .join(', '),
    );
  }
  if (r?.checks?.length) fact('Also passed', r.checks.join(', '));
  if (details && t) fact('Runs', t.samples.base.length + ' of each version, taken in turns');
}
