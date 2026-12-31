import { existsSync } from 'node:fs';
import { basename, join } from 'node:path';
import { findings } from './findings.js';
import { limitText, limitTitle } from './limits.js';
import { labels, measuredRows, quantity, type Metric } from './measurements.js';
import { version } from './meta.js';
import type { Attempt, Session, View } from './model.js';
import { headline } from './report.js';
import { page } from './studio/page.js';
import { type Plot, resourcePlots, trialPlots, validStoredPlots } from './studio/plots.js';
import { atomic, nonce, read } from './system.js';
import type { Vault } from './workspace.js';

type Activity = {
  id: string;
  date: string;
  kind: 'guard' | 'investigate' | 'service' | 'resources' | 'leaks';
  series?: number[][];
  plots?: Plot[];
  processCounter?: 'private' | 'rss';
  note?: string;
  title: string;
  state: string;
  rows: { label: string; value: string; detail: string }[];
};
const ms = (n: number) => n.toFixed(2) + ' ms';
const delta = (n: number) => (n > 0 ? '+' : '') + (n * 100).toFixed(1) + '%';

// Store only bounded summaries for standalone checks. Request bodies, CLI
// arguments, HTTP headers, raw Git subjects and environment stay out of Studio.
export function record(v: Vault, view: View) {
  const { service: s, regression: r, resources: u, leaks: l } = view;
  if (!s && !r && !u && !l) return;
  const id = 'run-' + nonce(),
    date = new Date().toISOString();
  const item: Activity = u
    ? {
        id,
        date,
        kind: 'resources',
        plots: resourcePlots(u),
        state: u.limits ? (u.limits.status === 'exceeded' ? 'rejected' : u.limits.status) : 'measured',
        title: 'Resource use · ' + u.runs + ' runs',
        note:
          'Observed outputs matched. ' +
          (u.scope.io ?? '') +
          ' ' +
          (u.directGpu
            ? 'Graphics diagnostics cover only the direct process. Child processes are excluded. No total GPU savings can be verified.'
            : u.metrics.gpu || u.metrics.vram
              ? 'Graphics readings cover the directly launched process.'
              : 'No process graphics reading was available.'),
        rows: [
          ...(u.limits?.checks ?? []).map((c) => ({
            label: limitTitle(c) + ' limit',
            value: c.status,
            detail: limitText(c),
          })),
          {
            label: 'Elapsed time',
            value: quantity(u.seconds, 'seconds'),
            detail: 'median of ' + u.runs + ' runs',
          },
          ...(['gpu', 'vram'] as const).flatMap((key) => {
            const m = u.directGpu?.[key];
            return m
              ? [
                  {
                    label: labels[key] + ' · direct only',
                    value: quantity(m.median, m.unit),
                    detail: 'Diagnostic only · child processes excluded',
                  },
                ]
              : [];
          }),
          ...(Object.keys(labels) as Metric[]).flatMap((key) => {
            const m = u.metrics[key];
            return m
              ? [
                  {
                    label: labels[key],
                    value: quantity(m.median, m.unit),
                    detail:
                      'Range ' +
                      quantity(Math.min(...m.samples), m.unit) +
                      ' – ' +
                      quantity(Math.max(...m.samples), m.unit),
                  },
                ]
              : [];
          }),
        ],
      }
    : l
      ? {
          id,
          date,
          kind: 'leaks',
          state: l.status,
          title:
            l.runtime === 'resident'
              ? 'Server process memory'
              : l.runtime === 'node'
                ? 'Node.js retained memory'
                : 'Python retained memory',
          processCounter: l.counter,
          series: l.passes.map((pass) => pass.checkpoints.map((point) => point.bytes)),
          note: l.reason,
          rows: [
            {
              label: l.mode === 'service' ? 'Requests per batch' : 'Calls per batch',
              value: String(l.callsPerBatch),
              detail: '10 measured batches per run',
            },
            ...(l.counter
              ? [
                  {
                    label: 'Measured process',
                    value: l.counter === 'private' ? 'Private bytes' : 'Resident size',
                    detail: 'Direct server process only. Caches and allocator retention can contribute.',
                  },
                ]
              : []),
            ...l.passes.map((p, i) => ({
              label: 'Run ' + (i + 1),
              value:
                quantity(p.checkpoints[0]!.bytes, 'bytes') +
                ' → ' +
                quantity(p.checkpoints.at(-1)!.bytes, 'bytes'),
              detail: p.status,
            })),
            ...(l.status === 'growth'
              ? [
                  {
                    label: 'Estimated growth',
                    value: quantity(l.bytesPerCall, 'bytes'),
                    detail: l.mode === 'service' ? 'per request' : 'per call',
                  },
                ]
              : []),
            ...l.sites.map((s) => ({
              label: s.file.slice(0, 200) + ':' + s.line,
              value: quantity(s.bytes, 'bytes'),
              detail: 'allocation site seen in both runs',
            })),
          ],
        }
      : s
        ? {
            id,
            date,
            kind: 'service',
            title: 'Local HTTP workload',
            state: 'measured',
            rows: [
              {
                label: 'Requests',
                value: String(s.requests),
                detail: s.requestsPerSecond.toFixed(1) + ' req/s',
              },
              { label: 'Median', value: ms(s.medianMs), detail: 'p95 ' + ms(s.p95Ms) },
              { label: 'Startup', value: ms(s.startupMs), detail: s.concurrency + ' concurrent' },
              ...s.routes.slice(0, 40).map((t) => ({
                label: t.method + ' ' + t.name.slice(0, 80),
                value: ms(t.medianMs),
                detail: 'p95 ' + ms(t.p95Ms) + ' · HTTP ' + t.status,
              })),
            ],
          }
        : {
            id,
            date,
            kind: r!.culprit || r!.comparisons.length > 1 ? 'investigate' : 'guard',
            title: r!.baseline.slice(0, 10) + ' → ' + r!.candidate.slice(0, 10),
            state: r!.status,
            rows: [
              {
                label: 'Allowed slowdown',
                value: delta(r!.slowdown),
                detail: 'vs ' + r!.baseline.slice(0, 12),
              },
              ...(r!.goal
                ? [
                    {
                      label: labels[r!.goal] + ' growth limit',
                      value: delta(r!.growth ?? 0.05),
                      detail: r!.metric
                        ? 'Investigating ' + (r!.metric === 'speed' ? 'elapsed time' : labels[r!.metric])
                        : 'Checked alongside elapsed time',
                    },
                  ]
                : []),
              ...(r!.culprit
                ? [
                    {
                      label: 'Likely first regression',
                      value: r!.culprit.slice(0, 12),
                      detail: 'first-parent history',
                    },
                  ]
                : []),
              ...r!.comparisons.flatMap((t) => [
                {
                  label: t.candidate.slice(0, 12) + (r!.goal ? ' · Time' : ''),
                  value: t.change === undefined ? '—' : delta(t.change),
                  detail:
                    (t.elapsedStatus ?? t.status) +
                    (t.low !== undefined && t.high !== undefined
                      ? ' · 95% ' + delta(t.low) + ' to ' + delta(t.high)
                      : ''),
                },
                ...(t.resource
                  ? [
                      {
                        label: t.candidate.slice(0, 12) + ' · ' + labels[t.resource.goal],
                        value: t.resource.change === undefined ? '—' : delta(t.resource.change),
                        detail:
                          t.resource.status +
                          ' · ' +
                          (t.resource.before === undefined || t.resource.after === undefined
                            ? t.resource.reason
                            : quantity(t.resource.before, t.resource.unit) +
                              ' → ' +
                              quantity(t.resource.after, t.resource.unit)) +
                          (t.resource.low !== undefined && t.resource.high !== undefined
                            ? ' · 95% ' + delta(t.resource.low) + ' to ' + delta(t.resource.high)
                            : ''),
                      },
                    ]
                  : []),
              ]),
            ],
          };
  const path = join(v.home, 'recent-checks.json');
  const previous = checks(v);
  atomic(path, JSON.stringify([item, ...previous].slice(0, 40)));
}
function checks(v: Vault) {
  try {
    const list = read<Activity[]>(join(v.home, 'recent-checks.json'));
    return Array.isArray(list)
      ? list
          .filter(
            (x) =>
              x &&
              ['guard', 'investigate', 'service', 'resources', 'leaks'].includes(x.kind) &&
              typeof x.title === 'string' &&
              typeof x.date === 'string' &&
              Array.isArray(x.rows) &&
              (x.plots === undefined || validStoredPlots(x.plots)) &&
              (x.series === undefined ||
                (Array.isArray(x.series) &&
                  x.series.length === 2 &&
                  x.series.every(
                    (p) =>
                      Array.isArray(p) &&
                      p.length === 11 &&
                      p.every((n) => Number.isSafeInteger(n) && n >= 0),
                  ))),
          )
          .slice(0, 40)
      : [];
  } catch {
    return [];
  }
}

function summary(s: Session, dir: string) {
  const { scan } = s;
  const found = findings(scan);
  const last = s.attempts.findLast((a) => a.result);
  const title = s.request.scenario
    ? basename(s.request.scenario)
    : (s.execution?.script ??
      s.request.workload ??
      (scan.workload && scan.workload !== 'adhoc' ? scan.workload : undefined) ??
      scan.hot.find((h) => h.known)?.symbol.file ??
      'Command');
  const state = (a: Attempt) =>
    a.verdict
      ? a.verdict.ok
        ? 'faster'
        : a.verdict.result === 'changed'
          ? 'result changed'
          : a.verdict.speed === 'unknown'
            ? 'unclear'
            : a.verdict.speed.replace('-', ' ')
      : a.result?.status === 'keep'
        ? 'faster'
        : 'unclear';
  return {
    id: s.id,
    date: s.created,
    kind: 'find',
    title: title.slice(0, 100),
    report: existsSync(join(dir, 'report.html')),
    state: last ? state(last) : 'measured',
    seconds: scan.seconds,
    summary: found.summary.replaceAll('`', ''),
    problems: found.findings.map((f) => ({
      label: f.label,
      title: f.title.replaceAll('`', ''),
      place: f.where ? f.where.file + (f.where.line ? ':' + f.where.line : '') : '',
      share: f.share,
      seconds: f.seconds,
      try: f.try,
    })),
    checks: s.attempts
      .filter((a) => a.result)
      .slice(-80)
      .map((a) => {
        const time = a.result!.timing;
        return {
          id: a.id,
          state: state(a),
          headline: headline(a),
          reason: a.verdict?.reason ?? a.result!.reason,
          warnings: a.verdict?.warnings ?? [],
          files: a.paths ?? [],
          timing: time && {
            before: time.before,
            after: time.after,
            ratio: time.speedup,
            low: time.low,
            high: time.high,
            noise: time.noise,
            resources: measuredRows(time),
            limits: time.limits?.checks.map(limitText),
            plots: trialPlots(time),
          },
        };
      }),
  };
}
/** One page with the saved runs of a project. */
export function studio(v: Vault) {
  const sessions = [];
  let skipped = 0;
  for (const id of v.list().slice(0, 40)) {
    try {
      sessions.push(summary(v.load(id), v.dir(id)));
    } catch {
      skipped++;
    }
  }
  const items = [...sessions, ...checks(v)].sort((a, b) => b.date.localeCompare(a.date));
  const path = join(v.home, 'studio.html');
  const json = JSON.stringify({ project: basename(v.root), version, items, skipped })
    .replaceAll('<', '\\u003c')
    .replaceAll('\u2028', '\\u2028')
    .replaceAll('\u2029', '\\u2029');
  atomic(path, page(json));
  return { path, sessions: sessions.length, checks: items.length - sessions.length, skipped };
}
