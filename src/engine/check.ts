import { lstatSync, mkdirSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { copy } from '../checkout.js';
import { measuredBy } from '../languages.js';
import { caps, enforceLimits, needsGraphics } from '../limits.js';
import { labels, targetMetric } from '../measurements.js';
import { rebuildHint, replayWarning, symbolId, timingWarning, unrecorded, version } from '../meta.js';
import type { Attempt, Options, Result, Session, SymbolRef, Verdict } from '../model.js';
import { ProblemError } from '../problems.js';
import { atomic, errorText, hash, nonce, worker } from '../system.js';
import { type CheckoutIdentity, git, releaseLibraries, safe, sealCopy, writeCommit } from '../workspace.js';
import { type Host, request } from './state.js';

type Changed = { functions: { id: string; kind: 'changed' | 'added' | 'removed' }[]; moduleLevel: boolean };
type Target = { focus: SymbolRef; runtime?: SymbolRef };

// Single calls can be repeated on both versions only for these. For the rest the whole command decides.
const replayed = /\.(?:py|[cm]?[jt]sx?)$/i;
const incomplete =
  /no replayable calls were recorded|unstable or unavailable original|inconclusive replay|incomplete observation|missing or partial write trace|insufficient whole-workload evidence|build did not refresh/i;

/** The functions to repeat call by call, or nothing when the edit reaches further than the functions `find` saw. */
function targets(s: Session, changed: Changed | undefined): Target[] | undefined {
  if (!changed || changed.moduleLevel || s.scan.level !== 'replay' || s.request.whole) return;
  if (changed.functions.some((f) => f.kind === 'removed')) return;
  const edited = changed.functions.filter((f) => f.kind === 'changed');
  if (!edited.length || edited.length > 8) return;
  const rows = edited.map(({ id }) =>
    s.scan.hot.find((h) => h.known && h.calls && replayed.test(h.symbol.file) && symbolId(h.symbol) === id),
  );
  if (rows.some((h) => !h)) return;
  return rows.map((h) => ({ focus: h!.symbol, ...(h!.runtime ? { runtime: h!.runtime } : {}) }));
}

/** Compares the files as they are now with the copy that `find` measured. */
export async function check(engine: Host, s: Session, o: Options): Promise<Attempt> {
  const v = engine.vault;
  const state = v.dir(s.id);
  const base = join(state, 'base');
  const prebuilt = s.execution?.prebuilt ?? (s.scan.prebuilt ? 'The program' : undefined);
  if (prebuilt)
    throw new ProblemError(
      'rebuild_required',
      prebuilt +
        ' was built before it was measured, so an edit to the sources cannot reach it. ' +
        rebuildHint,
    );
  engine.progress('Reading what changed');
  const { paths, patch } = v.changes(s);
  if (!paths.length)
    throw new ProblemError(
      'nothing_changed',
      'The files are the same as when find measured them. Edit the code, then run check again.',
    );
  if (Buffer.byteLength(patch) > 4_000_000)
    throw new Error('More than 4 MB changed since find. Run find again on the version to compare with.');

  const id = 'a' + (Math.max(0, ...s.attempts.map((a) => Number(a.id.slice(1)) || 0)) + 1);
  const attempt: Attempt = { id, paths, patch: hash(patch) };
  const dir = join(state, id);
  mkdirSync(dir, { mode: 0o700 });
  atomic(join(dir, 'change.patch'), patch);
  try {
    attempt.result = await compare(engine, s, o, attempt, patch);
  } catch (error) {
    if (engine.signal?.aborted || error instanceof ProblemError) throw error;
    const reason = errorText(error);
    attempt.result = { status: incomplete.test(reason) ? 'inconclusive' : 'rejected', reason };
  }
  attempt.verdict = verdict(attempt.result);
  // An edit to the benchmark can look faster by doing less.
  const driver = paths
    .map((file) => [file, measuredBy(base, file)] as const)
    .find(([, workload]) => workload);
  if (driver)
    attempt.verdict.warnings.unshift(
      driver[0] + ' decides how much work is measured. Check that it still does the same amount.',
    );
  attempt.verifiedAt = new Date().toISOString();
  s.attempts.push(attempt);
  v.save(s);
  return attempt;
}

async function compare(
  engine: Host,
  s: Session,
  o: Options,
  attempt: Attempt,
  patch: string,
): Promise<Result> {
  const v = engine.vault;
  const state = v.dir(s.id);
  const made = new Map<string, CheckoutIdentity>();
  const verify = (path: string) => {
    if (safe(state, attempt.id + '/' + basename(path)) !== path) throw new Error('A private copy moved.');
    const stat = lstatSync(path, { bigint: true });
    const known = made.get(path);
    if (!stat.isDirectory() || (known && (stat.dev !== known.dev || stat.ino !== known.ino)))
      throw new Error('A private copy was replaced.');
    return stat;
  };
  try {
    engine.progress('Making two copies: the original and yours');
    const [candidate, original] = ['new-', 'old-'].map((name) => {
      // Short names: some compilers on Windows refuse paths over 260 characters.
      const path = join(state, attempt.id, name + nonce());
      mkdirSync(path, { mode: 0o700 });
      const { dev, ino } = verify(path);
      made.set(path, { dev, ino });
      return path;
    }) as [string, string];
    const copies = await Promise.allSettled(
      [candidate, original].map((dest) => copy(v, s, dest, engine.progress, engine.signal, made.get(dest))),
    );
    for (const job of copies) if (job.status === 'rejected') throw job.reason;
    engine.signal?.throwIfAborted();
    verify(candidate);
    verify(original);
    if (s.engine !== version) {
      const { useBuilt } = await import('../ts/built.js');
      const execution = { ...s.execution, argv: s.execution?.argv ?? s.request.argv };
      useBuilt(v.root, candidate, execution, s.request.workload);
      if (execution.prebuilt) throw new ProblemError('rebuild_required', 'Run find again. ' + rebuildHint);
    }
    git(candidate, ['apply', '--index', '--whitespace=nowarn', '-'], Buffer.from(patch));
    writeCommit(candidate, 'Check ' + attempt.id);
    sealCopy(candidate);

    const changed = await worker<Changed>(
      { op: 'changes', state, base: original, candidate, paths: attempt.paths },
      engine.progress,
      engine.signal,
    ).catch(() => undefined);
    if (changed) attempt.functions = changed.functions.map((f) => f.id);
    let single = targets(s, changed);
    const { isolatedPython } = await import('../regression/python.js');
    const isolated = () => isolatedPython(v.root, engine.signal);
    if (!single && !isolated())
      throw new Error(
        'incomplete observation. The Python environment imports this project from its own folder, so both copies would run the same code. Use an environment without an editable install.',
      );
    const limits = caps(o);
    const goal = o.goal ?? s.request.goal;
    const judge = (scope: Target[] | undefined) =>
      worker<Result>(
        {
          ...request(s, state),
          op: 'verify',
          whole: !scope,
          base: original,
          candidate,
          diff: patch,
          target: scope?.[0]!.focus,
          paths: attempt.paths,
          runtimeTarget: scope?.[0]!.runtime,
          additional: scope?.slice(1),
          goal,
          slowdown: o.slowdown,
          gain: o.gain ?? s.request.gain,
          runs: o.runs ?? s.request.runs,
          graphics: needsGraphics(limits, goal ? [goal] : []),
        },
        engine.progress,
        engine.signal,
      );
    let result: Result;
    try {
      result = await judge(single);
    } catch (error) {
      const why = errorText(error);
      if (!single || !unrecorded.test(why) || !isolated()) throw error;
      engine.progress('Single calls cannot be repeated. Comparing the whole command instead');
      single = undefined;
      result = await judge(undefined);
      result.fallback = 'Single calls could not be repeated, so the whole command was compared.';
    }
    result.level = single ? 'replay' : 'workload';
    await recount(result, limits);
    if (copies[0]?.status === 'fulfilled' && copies[0].value)
      releaseLibraries(state, attempt.id + '/' + basename(candidate), copies[0].value);
    return result;
  } finally {
    for (const [path, id] of made) {
      try {
        verify(path);
        if (id.ino) await rm(path, { recursive: true, force: true, maxRetries: 3 });
      } catch {
        // A file still open somewhere must not hide the answer.
      }
    }
  }
}

/** Works the times out again, apart from the worker, and applies the person's own limits. */
async function recount(result: Result, limits: ReturnType<typeof caps>) {
  if (!result.timing) {
    if (result.status === 'keep') {
      result.status = 'inconclusive';
      result.reason = 'No times were measured.';
    }
    return;
  }
  const { recheckTime, confirmedTiming } = await import('../calibration.js');
  const again = recheckTime(result.timing);
  if (again) result.timing.recheck = again;
  enforceLimits(limits, result);
  if (result.status !== 'keep') return;
  if (!again || !confirmedTiming(result.timing, again)) {
    result.status = 'inconclusive';
    result.reason = 'A second reading of the same times does not agree. Run check again with more --runs.';
  } else if (!result.observed) {
    result.status = 'inconclusive';
    result.reason = 'Nothing the program printed or wrote could be compared.';
  }
}

const differs = /differs? from original|outside writes differ|replay mismatch/i;
const failedCheck = /^(?:target build|build|lint|typecheck|test|[\w -]+) failed\./i;

/** The worker's answer in the two questions a person has: is it faster, and does it still do the same? */
export function verdict(r: Result): Verdict {
  const t = r.timing;
  const metric = targetMetric(t);
  const reading = metric ? t?.resources?.[metric] : undefined;
  const low = metric ? reading?.low : t?.low;
  const high = metric ? reading?.high : t?.high;
  const noise = (metric ? reading?.noise : t?.noise) ?? 0;
  const goal = 1 / (1 - (t?.minGain ?? 0));
  const what = metric ? labels[metric].toLowerCase() : 'time';
  const warnings = [replayWarning(r), t && timingWarning(r), r.fallback].filter((x): x is string => !!x);

  // Times are taken only after both versions gave the same result.
  let result: Verdict['result'] = t ? 'same' : 'unknown';
  if (!t && r.status === 'rejected' && (differs.test(r.reason) || failedCheck.test(r.reason)))
    result = 'changed';
  let speed: Verdict['speed'] = 'unknown';
  if (t && r.status === 'keep') speed = 'faster';
  else if (t && low != null && high != null) {
    if (high < 1 / (1 + Math.max(noise, 0.01))) speed = 'slower';
    // The whole interval is under the smallest gain that counts: enough was measured to say no.
    else if (high < goal || high < 1 + noise) speed = 'not-faster';
  }
  const ok = speed === 'faster' && result === 'same';
  const times = (n: number) => (n >= 10 ? n.toFixed(0) : n.toFixed(2)) + '×';
  const ratio = metric ? (reading?.ratio ? 1 / reading.ratio : undefined) : t?.speedup;
  const headline = ok
    ? metric
      ? 'Better: ' + what + ' went down ' + (ratio ? times(ratio) : '') + ', and the result is the same.'
      : 'Faster: ' + (ratio ? times(ratio) : '') + ', and the result is the same.'
    : result === 'changed'
      ? failedCheck.test(r.reason)
        ? 'It no longer passes: ' + r.reason.split(' failed')[0] + ' failed.'
        : 'The result changed.'
      : speed === 'slower'
        ? 'Slower than before.'
        : speed === 'not-faster'
          ? 'Not faster by enough to count.'
          : t?.limits?.status === 'exceeded'
            ? 'Over a limit you set.'
            : 'I cannot tell.';
  const next = ok
    ? undefined
    : result === 'changed'
      ? 'Correct the edit, then run check again.'
      : speed === 'slower' || speed === 'not-faster'
        ? 'Undo the edit or try another cause from find.'
        : t
          ? 'Close other programs, give the command more work or use more --runs.'
          : 'See the reason, then run check again.';
  return { speed, result, ok, headline, reason: r.reason, ...(next ? { next } : {}), warnings };
}
