import type { Hot, HotLine, Scan, Opportunity, SymbolRef } from './model.js';
import { costly, whole } from './hot-lines.js';
import { subject, symbolId } from './meta.js';
export { reach } from './hot-lines.js';
import { applicationSource, protectedSource } from './languages.js';

const waits = new Set([
  'n-plus-one',
  'sequential-waits',
  'repeated-io',
  'polling',
  'lock-wait',
  'idle-wait',
]);
const pct = (n: number) => (n * 100).toFixed(1) + '%';
const label = (n: number) => n.toLocaleString('en-US');
export const factsFor = (scan: Scan, h: Hot) => scan.links?.[symbolId(h.runtime ?? h.symbol)];
const matches = (h: Hot, t: SymbolRef) => symbolId(h.symbol) === symbolId(t);
export function outputWarnings(scan: Scan) {
  const compared = scan.stdoutChecks ?? {};
  const warnings: string[] = [];
  if (compared.baseline === false)
    warnings.push(
      'The original command produced different output across runs. Choose a repeatable result.',
    );
  if (compared.profile === false)
    warnings.push('Output changed during profiling. Check that the run followed the same code path.');
  if (compared.census === false)
    warnings.push('Output changed while counting calls. Those counts were discarded.');
  const policy = scan.stdoutPolicy;
  if (policy?.mode === 'ignore')
    warnings.push('Standard output is ignored by fast.toml. Review the other checks.');
  if (policy?.mode === 'filtered')
    warnings.push(
      'Standard output excludes lines matching ' +
        policy.patterns +
        (policy.patterns === 1 ? ' pattern' : ' patterns') +
        ' in fast.toml.',
    );
  return warnings;
}
// A fingerprint describes the inputs, never the effects of another call.
// Quick and native profiles can lack a purity verdict altogether.
export function preserveCalls(scan: Scan, h: Hot) {
  const facts = factsFor(scan, h);
  return !!(
    (scan.level === 'replay' && !scan.quick && h.pure === false) ||
    h.waits?.length ||
    facts?.effects.length ||
    facts?.io.length ||
    scan.issues.some(
      (f) =>
        (waits.has(f.kind) || (f.kind === 'repeated-call' && f.blockers?.length)) &&
        f.targets.some((t) => matches(h, t) || (h.runtime && symbolId(h.runtime) === symbolId(t))),
    )
  );
}
function reusable(scan: Scan, h: Hot) {
  return (
    !!h.pure &&
    !scan.quick &&
    !Object.values(scan.stdoutChecks ?? {}).includes(false) &&
    !preserveCalls(scan, h)
  );
}
export function cacheable(scan: Scan, h: Hot) {
  return !!h.distinct && reusable(scan, h);
}
export function issueFor(scan: Scan, h: Hot) {
  const relevant = scan.issues.filter((f) => f.targets.some((t) => matches(h, t)));
  return (
    relevant.find((f) => waits.has(f.kind)) ??
    relevant.find((f) => f.kind !== 'hot-compute' && f.kind !== 'repeated-call') ??
    relevant.find((f) => f.kind === 'repeated-call' && cacheable(scan, h)) ??
    relevant.find((f) => f.kind === 'hot-compute')
  );
}

// The part of the run in a function and in what it called outside the project. A Python function that
// only calls built-ins has next to no time of its own, and still it is the one that asked for theirs.
export function chargedShare(scan: Scan, h: Hot) {
  if (!h.charged || h.charged <= h.self) return h.share;
  const known = h.self > 0 && h.share > 0 ? h : scan.hot.find((x) => x.self > 0 && x.share > 0);
  if (known) return Math.min(1, Math.max(h.share, (h.charged * known.share) / known.self));
  // Every project sample may be in an external call. The clean run has a different clock.
  const wall = scan.profileSeconds;
  if (
    scan.level === 'replay' &&
    h.sampled &&
    h.self === 0 &&
    h.share === 0 &&
    wall &&
    Number.isFinite(wall) &&
    h.charged <= h.total &&
    h.total <= wall
  )
    return h.charged / wall;
  return h.share;
}
// Stack totals overlap. Use only a region actually identified by the worker,
// never a wrapper's raw inclusive time. When the self samples are dispersed
// across many helpers the enclosing algorithm can be the best place to edit.
export function shareOf(scan: Scan, h: Hot) {
  const issue = issueFor(scan, h);
  if (
    issue?.kind === 'hot-compute' &&
    h.sampled !== false &&
    issue.share >= 0.2 &&
    issue.share > h.share &&
    h.total > h.self &&
    issue.targets.length === 1 &&
    !scan.hot.some((child) => child !== h && child.known && chargedShare(scan, child) * 2 >= issue.share)
  )
    return issue.share;
  const own = chargedShare(scan, h);
  return issue && waits.has(issue.kind) ? Math.max(own, issue.share) : own;
}
export function allocationBytes(scan: Scan, h: Hot) {
  const n = factsFor(scan, h)?.allocation?.bytes;
  return n && Number.isFinite(n) && n > 0 ? n : 0;
}

/** The functions of the project by what they cost, the most expensive first. */
export function priorities(scan: Scan) {
  const ranked = scan.hot.filter(
    (h) => h.known && !/^[<(]/.test(h.symbol.name) && !protectedSource(h.symbol.file),
  );
  const measured = ranked.filter((h) => h.self > 0 || h.calls || shareOf(scan, h) > 0);
  return (measured.length ? measured : ranked)
    .map((h) => ({ h, share: shareOf(scan, h) }))
    .sort((a, b) => b.share - a.share || b.h.self - a.h.self)
    .map((row) => row.h);
}

export function costName(kind: string) {
  const names: Record<string, string> = {
    'n-plus-one': 'N+1 requests',
    'sequential-waits': 'Serial waits',
    'repeated-io': 'Repeated I/O',
    'memory-churn': 'Allocations',
    'hot-compute': 'CPU time',
    'repeated-call': 'Repeated inputs',
    'slow-startup': 'Startup',
    'library-hotspot': 'Library call',
    'linear-search-in-loop': 'Repeated search',
    'string-concat-in-loop': 'String building',
    'await-in-loop': 'Await inside a loop',
    'io-in-loop': 'I/O inside a loop',
    workload: 'Whole command',
  };
  return names[kind] ?? (kind.charAt(0).toUpperCase() + kind.slice(1)).replaceAll('-', ' ');
}

export const guidance: Record<string, [string, string]> = {
  'n-plus-one': [
    'Collect the lookup keys, fetch a batch and map results back to the original order.',
    'Check duplicate keys, missing rows, transaction boundaries and query counts.',
  ],
  'repeated-io': [
    'Test batching independent reads only if it preserves each request and its result.',
    'Check freshness, permissions, retries and write ordering.',
  ],
  'sequential-waits': [
    'Identify independent waits and test a small concurrency limit.',
    'Keep dependent operations in order. Check backpressure, cancellation and partial failures.',
  ],
  'memory-churn': [
    'Find the largest temporary collections. Fuse passes or reuse a private buffer.',
    'Compare peak memory and allocations. Check ownership and retained references.',
  ],
  'repeated-call': [
    'Try per-operation reuse with a key that covers every input.',
    'Check mutation, invalidation, bounded memory and whether equal results must be distinct objects.',
  ],
  serialization: [
    'Avoid intermediate encodings and compare a batched or streaming conversion.',
    'Check byte order, escaping, malformed inputs and output equivalence.',
  ],
  'slow-startup': [
    'Defer optional imports until first use and time both startup and that first request.',
    'Preserve initialization order, errors and side effects.',
  ],
  'library-hotspot': [
    'Reduce the number of calls across the library boundary, or compare its bulk API.',
    'Check dependency versions and behavior on invalid inputs.',
  ],
  'slow-tests': [
    'Share expensive immutable setup where isolation permits.',
    'Rerun the affected tests individually and in a different order.',
  ],
  'nested-loop': [
    'Index repeated lookups. For grids, hoist invariant work and traverse in storage order.',
    'Preserve duplicates, stable ordering and floating-point summation order.',
  ],
  'linear-search-in-loop': [
    'Build a lookup once outside the loop and reuse it across iterations.',
    'Preserve equality rules, missing entries, first matches and changes during iteration.',
  ],
  'sort-in-loop': [
    'Move invariant sorting outside the loop or maintain the required order incrementally.',
    'Check equal keys, comparator side effects and mutation of the original collection.',
  ],
  'regex-compile-in-loop': [
    'Compile an invariant pattern once within the parent operation.',
    'Preserve flags, match state and when invalid expressions throw.',
  ],
  'deep-copy-in-loop': [
    'Copy only the fields that change, or construct the final value in one pass.',
    'Check aliasing and whether callers can observe later mutations.',
  ],
  'serialize-in-loop': [
    'Move invariant encoding out of the loop or encode a batch once.',
    'Compare output ordering, error handling and special values.',
  ],
  'queue-on-array-in-loop': [
    'Test a cursor or deque for repeated operations at the front of the collection.',
    'Check memory retention, empty reads and whether the array escapes.',
  ],
  'string-concat-in-loop': [
    'Compare accumulating pieces and joining once for large inputs.',
    'Measure short and long inputs and check coercion and empty output.',
  ],
  'recursion-without-memo': [
    'Check for overlapping subproblems and test a local table or iterative solution.',
    'Verify the base cases, recursion order and memory bound.',
  ],
  'await-in-loop': [
    'Trace data dependencies between iterations before trying bounded parallel work.',
    'An await in a loop alone is no evidence that iterations are independent.',
  ],
  'io-in-loop': [
    'Measure the calls made per item and test batching if the reads are independent.',
    'A loop alone cannot establish an N+1 problem. Check write order and missing results.',
  ],
};
// A fast inner call is sometimes the wrong scale for an edit. Use measured
// caller→callee edges and resolved source sites, never the sum of stack times.
// The denominator comes from the same profile as the self sample. An
// uninstrumented run and a profiled run need not have the same duration.
function operationFor(scan: Scan, h: Hot, issue: ReturnType<typeof issueFor>): Opportunity['operation'] {
  if (
    scan.level === 'workload' ||
    !h.known ||
    h.sampled === false ||
    h.self <= 0 ||
    h.share <= 0 ||
    Object.values(scan.stdoutChecks ?? {}).includes(false) ||
    (issue && issue.kind !== 'hot-compute') ||
    protectedSource(h.symbol.file)
  )
    return;
  const f = factsFor(scan, h);
  if (!f?.callees.length || f.io.length || f.async) return;
  const profile = h.self / h.share,
    fraction = h.total / profile;
  if (!Number.isFinite(fraction) || fraction < 0.25 || fraction > 1.000001 || h.total < h.self) return;
  // A thin wrapper can contain the entire profile. Promote it only when the
  // profiler also identified it as a dominant computation.
  if (h.share < 0.05 && shareOf(scan, h) < 0.2) return;
  const callee = f.callees
    .filter(
      (row) =>
        Number.isFinite(row.seconds) &&
        row.seconds > 0 &&
        row.seconds <= h.total &&
        symbolId(row.symbol) !== symbolId(h.runtime ?? h.symbol) &&
        !protectedSource(row.symbol.file) &&
        !/^[(<]/.test(row.symbol.name),
    )
    .sort((a, b) => b.seconds - a.seconds)[0];
  if (!callee || callee.seconds / profile < 0.05) return;
  const calls = f.sites.filter((s) => s.target === symbolId(callee.symbol));
  const site = calls.length === 1 ? { line: calls[0]!.line, loopDepth: calls[0]!.loopDepth } : undefined;
  const name = callee.symbol.name;
  const location = site ? ' at line ' + site.line : '';
  const nested = site && site.loopDepth >= 2;
  const experiment = nested
    ? 'Check which pairs can affect the result before calling ' +
      name +
      location +
      '. Try skipping impossible pairs or visiting only matches.'
    : 'Trace the work passed to ' +
      name +
      location +
      '. Check whether one pass can replace repeated traversals.';
  const validation = nested
    ? 'Compare every result, including missing matches, ordering, ties, offsets and boundary cases.'
    : 'Check order, duplicates, empty inputs and shared state. Compare output and peak memory.';
  return {
    profileShare: Math.min(fraction, 1),
    callee: callee.symbol,
    calleeShare: Math.min(callee.seconds / profile, 1),
    site,
    experiment,
    validation,
  };
}

// A profiler that sees the runtime names the one call outside the project that a function mostly waits
// for ("main.load spends 97% of its time in os.ReadFile"). The shape of the function's own loops says
// little then. Without a file in the note, a name that two functions share says nothing.
export function mostlyIn(scan: Scan, h: Hot) {
  if (scan.hot.filter((x) => x.symbol.name === h.symbol.name).length !== 1) return;
  const found = (scan.notes ?? []).flatMap((note) => {
    const match = /^(\S+) spends (\d+)% of its time in (\S+)$/.exec(note);
    return match && match[1]!.endsWith('.' + h.symbol.name) ? [{ share: match[2]!, call: match[3]! }] : [];
  });
  return found.length === 1 ? found[0] : undefined;
}
const parts: Record<string, string> = {
  project: 'Your functions, with the libraries they call',
  loading: 'Loading modules',
  'top-level': 'Top-level code of your files',
  collector: 'Garbage collection',
  idle: 'Waiting',
  library: 'Library code no function of yours called',
  runtime: 'Work of the runtime itself',
  outside: 'Starting and ending the runtime',
};
/** Where all of the run went, in words. Parts too small to act on are left out. */
export const wholeRun = (scan: Scan) =>
  (scan.account ?? [])
    .filter((part) => part.share >= 0.02 && parts[part.kind])
    .map((part) => ({ ...part, title: parts[part.kind]! }));
const instead: Record<string, string> = {
  loading: 'Load less, or load it later.',
  'top-level': 'Separate work in the entry script from module initialization.',
  collector: 'Look for objects made and dropped in a loop.',
  idle: 'Look at what the run waits for.',
  outside: 'Give the command more work before judging its functions.',
};
/** The libraries that take a part of the run worth acting on, with the function that uses each most. */
export const usedLibraries = (scan: Scan) =>
  (scan.libraries ?? [])
    .filter((row) => row.share >= 0.05)
    .slice(0, 3)
    .map((row) => ({
      name: row.name,
      share: row.share,
      caller: row.callers[0] ? subject(row.callers[0].symbol) : undefined,
    }));
/** The part of the run that no edit to a function reaches and that costs more than the best function to edit. */
export function overshadowing(scan: Scan, lead: Hot) {
  const part = wholeRun(scan).find((row) => instead[row.kind]);
  const library = usedLibraries(scan)[0];
  if (library && library.share >= 0.1 && library.share > Math.max(part?.share ?? 0, lead.share)) {
    const caller = library.caller ? ' It is called mostly by ' + library.caller + '.' : '';
    return {
      kind: 'library',
      title: library.name,
      share: library.share,
      text:
        'The library ' +
        library.name +
        ' takes ' +
        Math.round(library.share * 100) +
        '% of the run, more than any function of the project.' +
        caller +
        ' Profile the work inside each library call and compare compatible alternatives.',
    };
  }
  if (!part || part.share <= shareOf(scan, lead) || part.share < 0.1) return;
  return {
    ...part,
    text:
      part.title +
      ' takes ' +
      Math.round(part.share * 100) +
      '% of the run, more than any function. ' +
      instead[part.kind],
  };
}
function hotLines(scan: Scan, h: Hot): HotLine[] {
  const sites = factsFor(scan, h)?.sites ?? [];
  return (h.lines ?? []).slice(0, 3).map(([line, share]) => {
    const calls = sites.filter((s) => s.line === line);
    // Two calls on a line: the samples do not say which of them it was.
    const only = calls.length === 1 ? calls[0] : undefined;
    return {
      line,
      share,
      ...(only ? { call: only.name, loopDepth: only.loopDepth } : {}),
      ...(calls.length > 1 ? { calls: [...new Set(calls.map((s) => s.name))].slice(0, 4) } : {}),
    };
  });
}
/** Thresholds for suggesting that the user check repeated work at call sites. */
const manyCalls = 20_000;
const smallCall = 3e-6;
// Keep partial input evidence out of cacheable(), priorities and rewrite selection.
// Old sessions might have no prefix or might combine more than one process.
function countedPrefix(scan: Scan, h: Hot) {
  const p = h.inputPrefix;
  if (
    !p ||
    h.distinct != null ||
    !h.calls ||
    !h.known ||
    scan.quick ||
    Object.values(scan.stdoutChecks ?? {}).includes(false) ||
    !Number.isSafeInteger(h.calls) ||
    !Number.isSafeInteger(p.calls) ||
    !Number.isSafeInteger(p.distinct) ||
    p.calls < 64 ||
    p.calls >= h.calls ||
    p.distinct < 1 ||
    p.distinct > p.calls
  )
    return;
  return p;
}
function measuredCallers(scan: Scan, h: Hot) {
  return [...(factsFor(scan, h)?.callers ?? [])]
    .filter(
      (row) =>
        Number.isFinite(row.seconds) &&
        row.seconds > 0 &&
        symbolId(row.symbol) !== symbolId(h.runtime ?? h.symbol) &&
        !protectedSource(row.symbol.file),
    )
    .sort((a, b) => b.seconds - a.seconds);
}

// Several cheap helpers can point to the same place to avoid work. Report
// two examples at most, without adding shares or assuming identical inputs
// across helpers. These observations never participate in rewrite selection.
export function repeatedInputs(scan: Scan): Scan['repeatedInputs'] {
  if (!scan.links || scan.level === 'workload' || scan.quick || scan.prebuilt) return;
  const allowed = applicationSource([scan.profileArgv]);
  const leads = [];
  for (const h of scan.hot) {
    if (
      !h.inputPrefix ||
      h.sampled === false ||
      !(h.self > 0) ||
      !(h.share >= 0.02 && h.share <= 1) ||
      !h.calls ||
      h.calls < manyCalls ||
      h.waits?.length ||
      protectedSource(h.symbol.file)
    )
      continue;
    const prefix = countedPrefix(scan, h);
    if (!prefix || prefix.calls < 256 || prefix.distinct * 3 > prefix.calls) continue;
    if (!reusable(scan, h)) continue;
    const parent = measuredCallers(scan, h)[0]?.symbol;
    if (!parent || !allowed(parent.file) || !(parent.line > 0)) continue;
    leads.push({ parent, h, prefix });
  }
  leads.sort((a, b) => b.h.share - a.h.share);
  const file = leads[0]?.parent.file;
  if (!file) return;
  const sites: NonNullable<Scan['repeatedInputs']>['sites'] = [];
  for (const { parent, h, prefix } of leads) {
    if (parent.file !== file || sites.some((s) => s.line === parent.line && s.callee === h.symbol.name))
      continue;
    sites.push({
      caller: parent.name,
      line: parent.line,
      callee: h.symbol.name,
      selfShare: Math.round(h.share * 1000) / 1000,
      firstCalls: prefix.calls,
      estimatedDistinct: prefix.distinct,
    });
    if (sites.length === 2) break;
  }
  return { file, sites };
}
const words = (names: string[]) =>
  names.length < 2 ? (names[0] ?? '') : names.slice(0, -1).join(', ') + ' and ' + names.at(-1);
/** A low cost per call does not bound the savings across all calls. */
function callAdvice(
  scan: Scan,
  h: Hot,
  prefix: Hot['inputPrefix'],
): { each: string; text: string } | undefined {
  if (!h.calls || h.calls < manyCalls || h.sampled === false) return;
  const each = Math.max(h.charged ?? 0, h.self) / h.calls;
  if (!(each > 0)) return;
  const time = each >= 1e-6 ? (each * 1e6).toFixed(1) + ' µs' : Math.max(Math.round(each * 1e9), 1) + ' ns';
  // Where most of the time is spent below it, the work there is the thing to look at.
  if (each > smallCall || shareOf(scan, h) > chargedShare(scan, h) * 1.5) return { each: time, text: '' };
  const callers = measuredCallers(scan, h);
  const reuse = reusable(scan, h);
  if (reuse && prefix && prefix.distinct * 3 <= prefix.calls) {
    const parent = callers[0]?.symbol;
    const where = parent ? ' in ' + symbolId(parent) : ' at the caller';
    return {
      each: time,
      text:
        'Inputs repeat early. Check if that holds later. Try computing once per item' +
        where +
        ' only if state and side effects allow it.',
    };
  }
  const from = callers.length
    ? ' Check calls from ' + words(callers.slice(0, 2).map((row) => subject(row.symbol))) + '.'
    : '';
  return {
    each: time,
    text:
      'It runs ' +
      label(h.calls) +
      ' times at about ' +
      time +
      (reuse
        ? ' each. Check whether you can avoid repeated calls or reduce the work per call.'
        : ' each. Reduce the work within each call while preserving call order.') +
      from,
  };
}
// What the work on a line is, and what to try about it.
type Deed = [does: string, instead: string];
const deeds = {
  query: ['runs a database query', 'Ask for many rows in one query, or keep an answer that repeats.'],
  request: ['makes a web request', 'Ask for many items in one request, or keep an answer that repeats.'],
  files: ['works with files', 'Do it once and keep the result, or handle many files at once.'],
  program: ['starts a program', 'Start it once and hand it many items.'],
  regex: [
    'compiles a regular expression',
    'Reuse a compiled expression only for fixed patterns and flags. Preserve match state.',
  ],
  encode: ['converts data to or from text', 'Convert once and pass the result on.'],
  sort: ['sorts', 'Sort once and keep the order, or pick only the few items that are needed.'],
  copy: ['copies a whole structure', 'Copy only what changes.'],
  search: ['searches a list item by item', 'Build a set or a map once when the same list is asked often.'],
  memory: ['allocates new memory', 'Give it its full size once, or reuse a buffer.'],
  format: ['builds text from a format', 'Write the parts directly when the format is fixed.'],
  list: ['builds a new list', 'Keep the list while its input does not change, or do the work in one pass.'],
} satisfies Record<string, Deed>;
// Calls whose name leaves no doubt about what they do. A heavy one says where the time is even next
// to other calls; a light one only where the line calls no function of the project.
const byName: [name: RegExp, deed: keyof typeof deeds, heavy: boolean, files?: RegExp][] = [
  [
    /(^|\.)(query_row|query_map|QueryRow|QueryRowContext|QueryContext|ExecContext|executemany|fetchone|fetchall)$/,
    'query',
    true,
  ],
  [
    /^(os\.(ReadFile|ReadDir|Open|OpenFile|Create|Stat|Lstat|WriteFile)|ioutil\.(ReadFile|ReadDir|WriteFile)|(fs\.)?(readFile|writeFile|appendFile|readdir|stat|lstat|exists|open)Sync|File\.(Read|Write|Open)\w*|(std::)?fs::(read|write|read_to_string|read_dir|metadata)|File::(open|create))$/,
    'files',
    true,
  ],
  [
    /^(open|os\.(stat|lstat|listdir|scandir|walk|remove|unlink|rename|replace|makedirs|mkdir)|os\.path\.(exists|lexists|isfile|isdir|getsize|getmtime)|shutil\.\w+)$/,
    'files',
    true,
    /\.py$/,
  ],
  [/^subprocess\.(run|call|check_call|check_output|Popen)$/, 'program', true, /\.py$/],
  [
    /^(execSync|execFileSync|spawnSync|(child_process|cp)\.(exec|execFile|spawn)Sync|exec\.Command)$/,
    'program',
    true,
  ],
  [
    /^(requests\.(get|post|put|patch|delete|head|request)|fetch|http\.(Get|Post|PostForm|Head))$/,
    'request',
    true,
  ],
  [/^(re\.compile|regexp\.(Must)?Compile(POSIX)?|RegExp|(regex::)?Regex::new)$/, 'regex', true],
  [
    /^(JSON\.(parse|stringify)|json\.(loads?|dumps?|Marshal|MarshalIndent|Unmarshal)|pickle\.(loads?|dumps?)|serde_json::(from|to)_\w+)$/,
    'encode',
    true,
  ],
  [/^(structuredClone|copy\.deepcopy|deepcopy|(_\.)?cloneDeep)$/, 'copy', true],
  [
    /^(sorted|sort\.(Slice|SliceStable|Sort|Stable|Strings|Ints|Float64s)|slices\.Sort\w*)$|\.(sort|toSorted|sort_by|sort_by_key|sort_unstable\w*)$/,
    'sort',
    false,
  ],
  [/^slices\.(Contains|ContainsFunc|Index|IndexFunc)$/, 'search', false],
  [/^make$/, 'memory', false, /\.go$/],
  [/^fmt\.(Sprintf|Sprint|Sprintln|Fprintf|Appendf|Errorf)$/, 'format', false],
  [
    /^(Array\.from|Object\.(keys|values|entries))$|\.(map|filter|flatMap)$/,
    'list',
    false,
    /\.[cm]?[jt]sx?$/,
  ],
];
const measured: Record<string, keyof typeof deeds> = {
  sql: 'query',
  http: 'request',
  'file-read': 'files',
  'file-write': 'files',
  subprocess: 'program',
};
/** What the map and the run know a line does: input or output seen there, or a call with a telling name. */
function deedAt(scan: Scan, h: Hot, line: number) {
  const facts = factsFor(scan, h);
  const sites = facts?.sites.filter((s) => s.line === line) ?? [];
  const inLoop = sites.some((s) => s.loopDepth > 0);
  const seen = facts?.io.find((op) => op.line === line && Object.hasOwn(measured, op.kind));
  if (seen) return { deed: deeds[measured[seen.kind]!], inLoop };
  // A function of the project is not what its name says, and it is likely where the line's time is.
  const outside = sites.filter((s) => !s.target);
  const own = sites.length > outside.length;
  for (const [name, deed, heavy, files] of byName) {
    if (own && !heavy) continue;
    if (files && !files.test(h.symbol.file)) continue;
    if (outside.some((s) => name.test(s.name))) return { deed: deeds[deed], inLoop };
  }
}
// One line that takes most of a function's time is where to look, whatever else the function holds.
function lineAdvice(scan: Scan, h: Hot, lines: HotLine[]): string | undefined {
  const [first, second] = lines;
  if (!first || first.share < whole(h) * 0.4) return;
  const where = 'Start at line ' + first.line + ', ' + pct(first.share) + ' of the run.';
  const found = deedAt(scan, h, first.line);
  if (found) {
    const [does, instead] = found.deed;
    const when = found.inLoop ? ' on every pass of a loop. ' : ' each time it runs. ';
    return where + ' It ' + does + when + instead;
  }
  if (first.call)
    return (
      where +
      ' Check whether ' +
      first.call +
      (first.loopDepth
        ? ' can run less often inside the loop or do less each time.'
        : ' can do less, or be skipped when nothing changed.')
    );
  return (
    where +
    (second && second.share >= whole(h) * 0.2
      ? ' Line ' + second.line + ' takes ' + pct(second.share) + '.'
      : '') +
    (first.calls ? ' It calls ' + words(first.calls) + '.' : '') +
    ' Check how often it runs and whether each pass is needed.'
  );
}
/** The library this function's time goes to, when most of it does. */
function mostlyLibrary(scan: Scan, h: Hot) {
  const own = shareOf(scan, h);
  for (const row of scan.libraries ?? []) {
    const asked = row.callers.find((caller) => matches(h, caller.symbol))?.share ?? 0;
    if (asked >= 0.1 && asked >= own * 0.6) return { name: row.name, share: asked };
  }
}
export function opportunity(scan: Scan, h: Hot): Opportunity {
  const facts = factsFor(scan, h);
  const issue = issueFor(scan, h);
  const outside = mostlyIn(scan, h);
  const said = (kind: string) => !(outside && kind === 'nested-loop');
  const lines = hotLines(scan, h);
  const pattern = costly(h, facts?.patterns ?? []).find(
    (p) => Object.hasOwn(guidance, p.kind) && said(p.kind),
  );
  const specific =
    issue && !['hot-compute', 'repeated-call'].includes(issue.kind) && said(issue.kind) ? issue : undefined;
  const kind = specific?.kind ?? pattern?.kind ?? (issue && said(issue.kind) ? issue.kind : 'hot-compute');
  const share = shareOf(scan, h);
  const operation = operationFor(scan, h, issue);
  const evidence: string[] = [];
  if (h.sampled === false) evidence.push('No CPU samples');
  // The share of the finding is said once, in its title.
  else if (Math.abs(share - h.share) > 0.02) evidence.push(pct(h.share) + ' of the run in its own code');
  const charged = chargedShare(scan, h);
  if (charged >= h.share + 0.01) evidence.push(pct(charged) + ' with the library calls it makes');
  if (outside) evidence.push(outside.share + '% of it in ' + outside.call);
  if (operation) {
    evidence.unshift(pct(operation.profileShare) + ' of samples including callees');
    evidence.push(pct(operation.calleeShare) + ' through ' + operation.callee.name);
  } else if (issue?.kind === 'hot-compute' && share > charged)
    evidence.unshift(pct(share) + ' in this operation including the functions it calls');
  // A measured region can point to a useful caller with almost no local work.
  const wall = scan.profileSeconds;
  if (
    issue?.kind === 'hot-compute' &&
    share > charged &&
    share > scan.gain &&
    charged < scan.gain &&
    scan.level === 'replay' &&
    !scan.quick &&
    !scan.prebuilt &&
    scan.stdoutChecks?.profile === true &&
    !Object.values(scan.stdoutChecks).includes(false) &&
    h.sampled &&
    h.charged != null &&
    wall &&
    Number.isFinite(wall) &&
    h.self >= 0 &&
    h.self <= h.charged &&
    h.charged <= h.total &&
    h.total <= wall &&
    h.charged / wall < scan.gain
  )
    evidence.push('Local and library samples below ' + pct(scan.gain) + ' target. Trace callees first');
  if (specific && waits.has(kind)) evidence.push(pct(issue!.share) + ' in the measured wait pattern');
  else if (pattern && !specific)
    evidence.push(pattern.kind.replaceAll('-', ' ') + ' at line ' + pattern.line);
  if (h.calls && h.calls > 1)
    evidence.push(
      label(h.calls) +
        ' calls' +
        (h.distinct && h.distinct < h.calls
          ? ', about ' + label(h.distinct) + ' with different inputs'
          : ''),
    );
  const prefix = countedPrefix(scan, h);
  if (prefix)
    evidence.push(
      '~' + label(prefix.distinct) + ' distinct inputs in first ' + label(prefix.calls) + ' calls',
    );
  const often = callAdvice(scan, h, prefix);
  if (often) evidence.push('about ' + often.each + ' each');
  const library = outside || often?.text ? undefined : mostlyLibrary(scan, h);
  if (library) evidence.push(pct(library.share) + ' of the run in ' + library.name);
  const wait = h.waits?.toSorted((a, b) => b.seconds - a.seconds)[0];
  if (wait)
    evidence.push(
      'waits ' +
        Math.round(wait.seconds * 1000) +
        ' ms for ' +
        wait.command +
        (wait.count > 1 ? ' in ' + label(wait.count) + ' runs of it' : ''),
    );
  if (facts?.allocation) evidence.push(label(facts.allocation.bytes) + ' bytes attributed');
  const op = facts?.io[0];
  if (op)
    evidence.push(
      label(op.count) + ' ' + op.kind + ' operations · ' + Math.round(op.seconds * 1000) + ' ms',
    );
  const site = facts?.sites.find((s) => s.loopDepth);
  const measured = {
    focus: h.symbol,
    kind,
    share,
    selfShare: h.share,
    evidence: evidence.join(' · '),
    ...(lines.length ? { lines } : {}),
  };
  // Line, library and nested-loop advice can also suggest skipping calls.
  // Keep the measurements and any resolved edge, but respect observable work.
  if (!waits.has(kind) && kind !== 'memory-churn' && preserveCalls(scan, h)) {
    const first = lines[0];
    const deed = first && deedAt(scan, h, first.line)?.deed[0];
    const location = first
      ? 'Line ' + first.line + ' accounts for ' + pct(first.share) + ' of the run. '
      : site
        ? 'Inspect ' + site.name + ' at line ' + site.line + '. '
        : '';
    const call = first?.call;
    const trace = first?.calls
      ? 'Measure the calls on this line separately.'
      : call && call.length <= 80 && /^[\w.$]+$/.test(call)
        ? 'Trace ' +
          call +
          (first.loopDepth
            ? ' inside the loop. Separate setup from per-item work.'
            : '. Check the cost of preparing its inputs.')
        : deed
          ? 'Check how much data each call handles.'
          : undefined;
    const advice =
      [deed && 'It ' + deed + '.', trace, often?.text].filter(Boolean).join(' ') ||
      'Reduce the work within each call.';
    const suggestion = location + advice;
    const caution = 'Preserve the number and order of calls, state changes and errors.';
    return {
      ...measured,
      suggestion,
      caution,
      operation: operation && { ...operation, experiment: suggestion, validation: caution },
    };
  }
  const start = lineAdvice(scan, h, lines);
  const timer =
    kind === 'sequential-waits' && !!facts?.io.length && facts.io.every((op) => op.kind === 'sleep');
  const first = lines[0];
  const inLibrary =
    library && !specific && !pattern
      ? 'Most of its time is inside ' +
        library.name +
        (first ? ', from line ' + first.line : '') +
        '. Ask less of it: fewer calls, one call for many items, or a cheaper request.'
      : undefined;
  const [suggestion, caution] = timer
    ? [
        'Check why each iteration waits. Overlap only independent work if the delay is incidental.',
        'Keep deliberate pacing, backoff and rate limits. Preserve cancellation and completion order.',
      ]
    : outside && !specific && !pattern
      ? [
          'Check whether ' +
            subject(h.symbol) +
            ' can call ' +
            outside.call +
            ' less often or keep its result.',
          'Reuse a result only while what it was read from cannot change.',
        ]
      : (guidance[kind] ?? [
          (often?.text || undefined) ??
            start ??
            (site
              ? 'Check whether ' +
                site.name +
                ' at line ' +
                site.line +
                ' can run less often inside the loop.'
              : 'Trace the work in ' +
                subject(h.symbol) +
                ' and compare the number of passes on small and large inputs.'),
          'Compare outputs and side effects on empty, repeated and boundary inputs.',
        ]);
  return {
    ...measured,
    operation,
    suggestion: operation
      ? operation.experiment
      : inLibrary
        ? inLibrary
        : issue?.kind === 'hot-compute' && share > charged && !often?.text
          ? (start ? start + ' ' : '') +
            'Trace the work below ' +
            subject(h.symbol) +
            '. Look for repeated passes over the same data before changing a single helper.'
          : suggestion,
    caution: operation && !specific && !pattern ? operation.validation : caution,
  };
}
