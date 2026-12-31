import {
  chargedShare,
  costName,
  factsFor,
  guidance,
  mostlyIn,
  opportunity,
  priorities,
  shareOf,
  usedLibraries,
  wholeRun,
} from './insights.js';
import { protectedSource } from './languages.js';
import { subject, symbolId } from './meta.js';
import type { Finding, Findings, Hot, Issue, PortQuestion, Scan, SymbolRef } from './model.js';

type Draft = Omit<Finding, 'number' | 'seconds' | 'upTo'>;

/** Below this part of the run a problem is counted, not listed. */
const SMALL = 0.02;
const MOST = 12;

const types: Record<string, Finding['type']> = {
  'n-plus-one': 'repeat',
  'repeated-io': 'repeat',
  'repeated-call': 'repeat',
  'io-in-loop': 'disk',
  'sequential-waits': 'wait',
  polling: 'wait',
  'idle-wait': 'wait',
  'await-in-loop': 'wait',
  'lock-wait': 'lock',
  'slow-startup': 'startup',
  'memory-churn': 'memory',
  'library-hotspot': 'library',
};
// The worker counted these during the run. Everything else is a cost that was measured and a cause
// that was read from the code.
const counted = new Set([
  'n-plus-one',
  'repeated-io',
  'repeated-call',
  'sequential-waits',
  'slow-startup',
  'memory-churn',
]);

const waiting: Record<string, [string, string]> = {
  polling: [
    'Wait for the event itself (a callback, a condition, a notification) instead of asking again after a pause.',
    'Keep the timeout and what happens when the event never comes.',
  ],
  'lock-wait': [
    'Hold the lock for less time: do slow work before taking it, or split the data it protects.',
    'Every access that needs the lock must still take it, always in the same order.',
  ],
  'idle-wait': [
    'Find out what the pause is for. Remove it, shorten it, or do other work meanwhile.',
    'A pause can be there to respect a limit of another service. Keep it if so.',
  ],
  process: [
    'Start the program once for many items, or do its work inside this one.',
    'Keep its exit code, its error output and the order of the results.',
  ],
  library: [
    'Call the library fewer times with more data each time, or compare another one that does the same.',
    'Check the same inputs, including empty and wrong ones.',
  ],
  loading: [
    'Load modules only when they are first needed, and leave out those that are not used.',
    'Some modules do something when they load. Keep that and its order.',
  ],
  'top-level': [
    'Move this work into a function so that it runs only when it is needed.',
    'Other files may rely on what this code prepares.',
  ],
  collector: ['Make fewer short-lived objects in the busiest loop.', 'Compare peak memory too.'],
  idle: [
    'Look at what the program waits for: a pause, another program, the network or a lock.',
    'The wait may protect an order or a limit.',
  ],
  outside: [
    'Give the command more work, so that starting the program weighs less.',
    'Use the same input every time.',
  ],
};
const advice = (kind: string): [string, string] =>
  waiting[kind] ??
  guidance[kind] ?? [
    'Reduce the work done here, or do it fewer times.',
    'Compare the results on the same inputs.',
  ];

const place = (s: SymbolRef): Finding['where'] => ({ file: s.file, function: s.name, line: s.line });
const pct = (n: number) => Math.round(n * 100) + '%';

/** What was counted, once: the share is in the finding, and merged causes repeat each other's rows. */
function seen(issue: Issue) {
  const said = new Set<string>();
  return issue.evidence.flatMap(({ label, value }) => {
    const name = label.replace(/^[a-z]+(?:-[a-z]+)*: /, '');
    if (name === 'share of the run' || name === 'also explained by' || said.has(name)) return [];
    said.add(name);
    return [name + ': ' + value];
  });
}
/** Whether the busiest line asks an installed or built-in module, whose work is often compiled already. */
function inModule(scan: Scan, h: Hot) {
  const facts = factsFor(scan, h);
  const busiest = h.lines?.[0];
  if (!facts || !busiest || busiest[1] < h.share * 0.5) return false;
  const modules = new Set(facts.imports.filter((i) => !i.file).map((i) => i.module.split('.')[0]));
  return facts.sites.some(
    (s) => s.line === busiest[0] && !s.target && s.name.includes('.') && modules.has(s.name.split('.')[0]!),
  );
}

function fromIssue(scan: Scan, issue: Issue): Draft {
  const target = issue.targets[0];
  const spot = issue.locations?.[0];
  const hot = target && scan.hot.find((h) => symbolId(h.symbol) === symbolId(target));
  const lines = hot ? opportunity(scan, hot).lines : undefined;
  const [attempt, keep] = advice(issue.kind);
  return {
    kind: issue.kind,
    type: types[issue.kind] ?? 'compute',
    label: costName(issue.kind),
    // Native profilers write the function, its share and the pattern in one line.
    title:
      target && issue.title.includes(' · ')
        ? subject(target) + ' takes ' + pct(issue.share) + ' of the run'
        : issue.title,
    where: target
      ? { ...place(target)!, line: spot?.file === target.file ? spot.line : target.line }
      : spot && { file: spot.file, line: spot.line },
    share: issue.share,
    certainty:
      issue.certainty === 'measured' || (!issue.certainty && counted.has(issue.kind))
        ? 'measured'
        : 'likely',
    ...(lines?.length ? { lines } : {}),
    ...(issue.locations?.length
      ? { places: issue.locations.slice(0, 6).map(({ file, line, note }) => ({ file, line, note })) }
      : {}),
    evidence: seen(issue),
    try: attempt,
    keep,
  };
}
function fromFunction(scan: Scan, h: Hot): Draft {
  const row = opportunity(scan, h);
  const line = row.lines?.[0]?.line;
  const cause = row.kind !== 'hot-compute';
  return {
    kind: row.kind,
    type: types[row.kind] ?? 'compute',
    label: costName(row.kind),
    title: subject(h.symbol) + ' takes ' + pct(row.share) + ' of the run',
    where: { ...place(h.symbol)!, ...(line ? { line } : {}) },
    share: row.share,
    certainty: cause ? 'likely' : 'unknown',
    ...(row.lines?.length ? { lines: row.lines } : {}),
    evidence: row.evidence.split(' · '),
    try: row.suggestion,
    keep: row.caution,
  };
}
function general(
  kind: string,
  type: Finding['type'],
  title: string,
  share: number,
  evidence: string[],
  where?: Finding['where'],
): Draft {
  const [attempt, keep] = advice(kind);
  return {
    kind,
    type,
    label: costName(kind),
    title,
    share,
    evidence,
    certainty: 'measured',
    ...(where ? { where } : {}),
    try: attempt,
    keep,
  };
}

const interpreted: Record<string, string> = {
  py: 'Python',
  js: 'JavaScript',
  mjs: 'JavaScript',
  cjs: 'JavaScript',
  jsx: 'JavaScript',
  ts: 'TypeScript',
  mts: 'TypeScript',
  cts: 'TypeScript',
  tsx: 'TypeScript',
  rb: 'Ruby',
  php: 'PHP',
  r: 'R',
  lua: 'Lua',
};
/**
 * A question for the person, never a plan. Another language helps only where the time is computing in
 * one function: it does not shorten a wait, and a better algorithm comes first.
 */
function portQuestion(scan: Scan, listed: Draft[]): PortQuestion | undefined {
  const top = listed[0];
  if (scan.level === 'workload' || top?.kind !== 'hot-compute' || !top.where?.function) return;
  const h = priorities(scan).find(
    (row) => row.symbol.file === top.where!.file && row.symbol.name === top.where!.function,
  );
  const from = h && interpreted[h.symbol.file.split('.').at(-1)!.toLowerCase()];
  if (!h || !from || protectedSource(h.symbol.file)) return;
  const share = chargedShare(scan, h);
  // Time inside a built-in or a library is compiled code already.
  if (
    share < 0.5 ||
    h.waits?.length ||
    factsFor(scan, h)?.io.length ||
    mostlyIn(scan, h) ||
    inModule(scan, h)
  )
    return;
  return {
    function: h.symbol.name,
    file: h.symbol.file,
    share,
    from,
    question:
      'Keep it in ' +
      from +
      ', or prepare a port to Rust? ' +
      h.symbol.name +
      ' takes ' +
      pct(share) +
      ' of the run.',
  };
}

const sameFunction = (d: Draft, s: SymbolRef) => d.where?.file === s.file && d.where.function === s.name;
/** The repeated work or wait that this function does its part of, when nothing else calls it. */
function calledBy(scan: Scan, h: Hot, drafts: Draft[]) {
  const callers = factsFor(scan, h)?.callers ?? [];
  if (callers.length !== 1) return;
  return drafts.find(
    (d) => ['repeat', 'wait', 'lock'].includes(d.type) && sameFunction(d, callers[0]!.symbol),
  );
}

export function findings(scan: Scan): Findings {
  const drafts: Draft[] = [];
  // A specific cause says more than "this function is slow", so it takes that function's place.
  const known = new Map<string, number>();
  const cover = (target: SymbolRef, share: number) =>
    known.set(symbolId(target), Math.max(share, known.get(symbolId(target)) ?? 0));
  for (const issue of scan.issues) {
    if (issue.kind === 'hot-compute' || !(issue.share > 0)) continue;
    // Counts taken while the output changed are not evidence.
    if (issue.kind === 'repeated-call' && Object.values(scan.stdoutChecks ?? {}).includes(false)) continue;
    drafts.push(fromIssue(scan, issue));
    for (const target of issue.targets) cover(target, issue.share);
  }
  if (scan.level !== 'workload')
    for (const h of priorities(scan)) {
      const share = shareOf(scan, h);
      if (!(share > 0) || (known.get(symbolId(h.symbol)) ?? 0) >= share * 0.5) continue;
      const row = fromFunction(scan, h);
      // The same cause in the same function is one problem, with the larger cost.
      const twin = drafts.findIndex((d) => d.kind === row.kind && sameFunction(d, h.symbol));
      if (twin >= 0) drafts[twin] = { ...row, certainty: drafts[twin]!.certainty };
      else {
        // A loop that asks one thing at a time was found where it calls this function.
        const asked = row.certainty === 'unknown' && calledBy(scan, h, drafts);
        if (asked) asked.share = Math.max(asked.share, Math.min(1, share));
        else drafts.push(row);
      }
      cover(h.symbol, share);
    }
  for (const row of usedLibraries(scan))
    if (!row.caller)
      drafts.push(
        general(
          'library',
          'library',
          'The library ' + row.name + ' takes ' + pct(row.share) + ' of the run',
          row.share,
          [],
        ),
      );
  for (const child of scan.childProcesses ?? []) {
    const share = scan.seconds > 0 ? Math.min(1, child.seconds / scan.seconds) : 0;
    if (child.site && (known.get(symbolId(child.site)) ?? 0) >= share * 0.5) continue;
    drafts.push(
      general(
        'process',
        'process',
        'Waits for the program ' + child.command,
        share,
        [
          child.count +
            (child.count === 1 ? ' run' : ' runs') +
            ', ' +
            child.seconds.toFixed(2) +
            ' s in all',
        ],
        child.site && { ...place(child.site)!, ...(child.line ? { line: child.line } : {}) },
      ),
    );
  }
  const account = wholeRun(scan);
  const explained = (type: Finding['type'][]) =>
    drafts.filter((d) => type.includes(d.type)).reduce((sum, d) => sum + d.share, 0);
  const covering: Record<string, Finding['type'][]> = {
    loading: ['startup'],
    'top-level': ['startup'],
    idle: ['wait', 'lock', 'repeat', 'disk', 'process'],
    collector: ['memory'],
    outside: ['startup'],
  };
  for (const part of account) {
    const by = covering[part.kind];
    // Starting the runtime matters only when it is much of the run.
    if (!by || part.share < (part.kind === 'outside' ? 0.4 : 0.1) || explained(by) >= part.share * 0.5)
      continue;
    drafts.push(
      general(
        part.kind,
        part.kind === 'idle' ? 'wait' : 'runtime',
        part.title + ': ' + pct(part.share) + ' of the run',
        part.share,
        [],
      ),
    );
  }

  drafts.sort((a, b) => b.share - a.share);
  const listed = drafts.filter((d) => d.share >= SMALL).slice(0, MOST);
  const port = portQuestion(scan, listed);
  return {
    summary: summary(scan, listed),
    findings: listed.map((d, i) => ({
      number: i + 1,
      ...d,
      seconds: d.share * scan.seconds,
      ...(d.share < 0.99 ? { upTo: 1 / (1 - d.share) } : {}),
    })),
    smaller: drafts.length - listed.length,
    account,
    ...(port ? { port } : {}),
    notes: scan.notes,
  };
}
function summary(scan: Scan, listed: Draft[]) {
  if (scan.level === 'workload') return 'Only the whole command was timed. No function was measured.';
  const top = listed[0];
  if (!top) return 'No part of the project takes enough time to be worth changing.';
  return top.title + (listed.length > 1 ? '. ' + (listed.length - 1) + ' more below.' : '.');
}

/** The problem a person means: its number, or a function by `path::name` or by name alone. */
export function pick(found: Findings, focus?: string): Finding | undefined {
  if (!focus) return found.findings[0];
  if (/^#?\d+$/.test(focus)) return found.findings.find((f) => f.number === Number(focus.replace('#', '')));
  const [file, name] = focus.includes('::') ? focus.replaceAll('\\', '/').split('::') : [undefined, focus];
  return found.findings.find(
    (f) =>
      f.where?.function &&
      (f.where.function === name || f.where.function.endsWith('.' + name)) &&
      (!file || f.where.file === file),
  );
}
