import { labels, quantity } from '../measurements.js';
import { bold, brandLine, coral, mint, muted, pct, width, wrap } from '../terminal.js';
import type { Check, Metric, Row } from './measure.js';
import { mostRuns } from './policy.js';
import type { Review } from './review.js';

const names = { time: 'Elapsed time', ...labels };
const heading = {
  preview: 'Review plan',
  skipped: 'No matching changes',
  pass: 'All workloads passed',
  regression: 'Performance regression',
  inconclusive: 'More evidence needed',
  mismatch: 'Behavior changed',
};
const blocked = {
  inputs: 'A driver, protected input, dependency or review policy changed. Review it separately.',
  execution: 'The comparison could not run. Check the build, commands and toolchain in a trusted checkout.',
  dependency: 'Dependency changes or local development links prevent an independent comparison.',
  baseline: 'The baseline could not be reproduced reliably.',
  mismatch: 'The result, test outcome or observed behavior differed. No speed claim is valid.',
  evidence: 'Incomplete measurements. Check the worker and retry.',
  output: 'The comparison needs unfiltered output or an observed file or state.',
  tests: 'The required tests or their previous coverage could not be confirmed.',
};
const short = (sha: string) => sha.slice(0, 12);
const change = (v?: number) => (v === undefined ? '—' : (v > 0 ? '+' : '') + pct(v));
const value = (row: Row, v?: number) => (v === undefined ? '—' : quantity(v, row.unit));
const limit = (row: Row) => (row.limit === undefined ? 'Info' : pct(row.limit));
const label = (row: Row) =>
  row.status === 'regression'
    ? 'Over limit'
    : row.status === 'pass'
      ? 'Pass'
      : row.status === 'measured'
        ? 'Info'
        : row.status === 'unavailable'
          ? 'Unavailable'
          : 'Uncertain';
/** Why one row could not be judged, with the numbers that say so. */
export function unsettled(row: Row) {
  const name = names[row.metric];
  const { low, high, noise, limit: most } = row;
  if (
    row.before === undefined ||
    row.after === undefined ||
    low === undefined ||
    high === undefined ||
    noise === undefined ||
    !most
  )
    return name + ' has no usable reading.';
  if (noise > most)
    return (
      name +
      ': the base measured against itself varied by ' +
      pct(noise) +
      ', more than the ' +
      pct(most) +
      ' limit, so a change that small cannot be told from chance.'
    );
  return (
    name +
    ': the change lies between ' +
    change(low) +
    ' and ' +
    change(high) +
    ', on both sides of the ' +
    pct(most) +
    ' limit.'
  );
}
const rowFor = (checks: Check[] | undefined, id: string, metric: Metric) =>
  checks?.find((c) => c.id === id)?.rows.find((r) => r.metric === metric);

function observations(c: Check) {
  const o = c.observed;
  if (!o) return '';
  const facts = [];
  if (o.stdout === 'exact') facts.push('Identical stdout');
  if (o.files) facts.push('Matching output files (' + o.files + ')');
  if (o.state) facts.push('Matching state checks (' + o.state + ')');
  if (c.tested)
    facts.push(c.testCounts ? 'Tests passed (' + c.testCounts.after + ')' : 'Test command passed');
  else facts.push('No test command recorded');
  return facts.join(' · ');
}

export function headline(r: Review) {
  const d = r.diagnosis;
  if (!d) return heading[r.status];
  const row = rowFor(r.checks, d.id, d.metric);
  if (!row) return heading[r.status];
  return (
    names[d.metric] +
    ' rose from ' +
    value(row, row.before) +
    ' to ' +
    value(row, row.after) +
    ' (' +
    change(row.change) +
    ') on ' +
    d.id +
    '.'
  );
}

export function source(r: Review) {
  const f = r.diagnosis?.hotspot;
  return f ? (r.project === '.' ? '' : r.project + '/') + f.file : undefined;
}

export function renderReview(r: Review, md = false, details = false) {
  const lines: string[] = [];
  const code = (s: string) => (md ? '`' + s + '`' : s);
  const title = (s: string) => lines.push('', md ? '### ' + s : '  ' + bold(s));
  const para = (s: string) => lines.push('', ...(md ? [s] : wrap(s, width() - 4).map((x) => '  ' + x)));
  const paint = r.status === 'pass' ? mint : ['preview', 'skipped'].includes(r.status) ? muted : coral;
  if (md) lines.push('## Fast Anything · ' + heading[r.status]);
  else
    lines.push(brandLine('Pull request'), '', ...wrap(heading[r.status]).map((x) => '  ' + paint(bold(x))));
  const d = r.diagnosis;
  if (d) para(headline(r));
  const scope =
    code(short(r.baseline)) +
    ' → ' +
    code(short(r.head)) +
    ' · ' +
    (r.project === '.' ? 'Repository root' : code(r.project)) +
    ' · ' +
    r.changedFiles +
    (r.changedFiles === 1 ? ' file in scope' : ' files in scope') +
    (r.outsideProject ? ' · ' + r.outsideProject + ' outside this project' : '');
  para(scope);
  if (r.omitted?.length) para('Outside the changed paths · ' + r.omitted.map(code).join(', '));
  if (r.status === 'preview') {
    para('No project commands ran. Each workload uses ' + r.runs + ' runs per group.');
    if (r.protectedInput) para(blocked.inputs);
    for (const w of r.workloads)
      para(
        code(w.id) +
          ' · ' +
          Object.entries(w.maxIncreasePercent)
            .map(([k, v]) => names[k as Metric] + ' +' + v + '%')
            .join(' · '),
      );
  }
  if (r.status === 'skipped')
    para('No project commands ran. This check covers only the configured project.');
  if (r.protectedInput && r.status !== 'preview') para(blocked.inputs);
  if (d) {
    const b = d.boundary,
      h = d.hotspot;
    if (b)
      para(
        (b.adjacent
          ? 'First failing commit on the tested first-parent path · ' + code(short(b.to))
          : 'Failure narrowed to ' + code(short(b.from)) + ' → ' + code(short(b.to))) +
          (b.probes.length
            ? ' · ' + b.probes.length + ' intermediate checks. This assumes one transition.'
            : ''),
      );
    if (h)
      para(
        'Changed function · ' +
          code(h.name) +
          ' in ' +
          code(source(r)! + '#L' + h.line) +
          ' · ' +
          pct(h.share) +
          ' of profiled self time' +
          (h.calls ? ' · ' + h.calls + ' calls' : ''),
      );
    if (h?.cause) para(h.cause + '. ' + (h.try ?? ''));
  }
  for (const c of r.checks) {
    if (c.reason === 'inputs') continue;
    title(c.id);
    if (c.reason) {
      const counts = c.testCounts;
      if (c.reason === 'tests' && counts?.after === null)
        para(
          `The candidate test summary is missing or unrecognized. Baseline · ${code(counts.runner)} · ${counts.before} passed`,
        );
      else para(blocked[c.reason]);
      continue;
    }
    if (md)
      lines.push(
        '',
        '| Metric | Base | Pull request | Change | Limit | Result |',
        '|:--|--:|--:|--:|--:|:--|',
      );
    for (const row of c.rows) {
      const old = value(row, row.before),
        now = value(row, row.after);
      const status = label(row);
      if (md) {
        const result = row.status === 'regression' ? '**' + status + '**' : status;
        lines.push(
          '| ' + [names[row.metric], old, now, change(row.change), limit(row), result].join(' | ') + ' |',
        );
      } else {
        const fields = [names[row.metric], status];
        if (row.before !== undefined && row.after !== undefined)
          fields.push(old + ' → ' + now + ' (' + change(row.change) + ')');
        if (row.limit !== undefined) fields.push('limit ' + limit(row));
        para(fields.join(' · '));
      }
    }
    if (c.extendedFrom)
      para(
        'The first ' +
          c.extendedFrom +
          ' runs per group settled nothing, so this workload was measured again with ' +
          c.runs +
          '. Only the second measurement is judged, by the same limits.',
      );
    para(observations(c));
    const open = c.rows.filter((x) => x.status === 'inconclusive');
    if (open.length)
      para(
        open.map(unsettled).join(' ') +
          ((c.runs ?? 0) >= mostRuns
            ? ' Give each run more work, or measure on a quieter machine.'
            : ' Give each run more work or collect more runs.'),
      );
  }
  if (r.checks.some((c) => c.rows.length)) {
    para(
      'Medians of ' +
        r.runs +
        ' runs per group' +
        (r.checks.some((c) => c.extendedFrom) ? ' (more where a workload was measured again)' : '') +
        ' on ' +
        (r.platform === 'win32'
          ? 'Windows'
          : r.platform === 'darwin'
            ? 'macOS'
            : r.platform === 'linux'
              ? 'Linux'
              : r.platform) +
        ' · base, unchanged control and pull request. ' +
        'Limits apply to increases. ' +
        (r.platform === 'win32' ? 'Peak memory counts committed memory across the Windows job.' : ''),
    );
    if (md || details) {
      if (md) lines.push('', '<details>', '<summary>Measurement intervals and revisions</summary>');
      else title('Measurement intervals and revisions');
      para(
        'Each 95% interval describes the change from its paired baseline. Control noise is measured separately.',
      );
      for (const c of r.checks) {
        const entries = c.rows.filter(
          (v) => v.low !== undefined && v.high !== undefined && v.noise !== undefined,
        );
        if (entries.length)
          para(
            c.id +
              ' · ' +
              entries
                .map(
                  (v) =>
                    names[v.metric] +
                    ' ' +
                    change(v.low) +
                    ' to ' +
                    change(v.high) +
                    ' (noise ' +
                    pct(v.noise!) +
                    ')',
                )
                .join(' · '),
          );
      }
      para('Target ' + code(r.base) + ' · Common ancestor ' + code(r.baseline) + ' · Head ' + code(r.head));
      para('Policy SHA-256 ' + code(r.policyHash));
      if (md) lines.push('', '</details>');
    }
  }
  return lines.join('\n') + '\n';
}
