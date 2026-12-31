import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Engine } from '../engine.js';
import { findings } from '../findings.js';
import type { Progress } from '../model.js';
import { localGit } from '../regression/git.js';
import { withTemporaryHome } from '../workspace.js';
import { DependencyError } from './dependencies.js';
import { findHotspot, locate, primaryFault, type Fault, type Boundary, type Hotspot } from './diagnosis.js';
import { combined, compareAll, type Check, type Metric, type Status } from './measure.js';
import type { Workload } from './policy.js';
import { privatePair, type Plan, type Pair, type Range } from './revisions.js';

export type Review = Range & {
  action: 'pr';
  schema: 1;
  status: Status | 'skipped' | 'preview';
  project: string;
  platform: NodeJS.Platform;
  runs: number;
  workloads: Pick<Workload, 'id' | 'maxIncreasePercent'>[];
  checks: Check[];
  omitted: string[];
  diagnosis?: { id: string; metric: Metric; boundary?: Boundary; hotspot?: Hotspot };
  protectedInput: boolean;
};

/** The slowest function among the changed ones, or nothing when the profile cannot say. */
async function hotspot(plan: Plan, pair: Pair, fault: Fault, progress: Progress, signal: AbortSignal) {
  if (plan.inputs.build) return;
  const w = fault.workload;
  const engine = new Engine(pair.dir, () => {}, signal);
  progress('Looking for the function that got slower in ' + w.id);
  const { session } = await engine.execute('find', { argv: w.run, workload: w.workload, noInfer: true });
  if (!session) return;
  const { scan, tree } = engine.vault.load(session);
  if (tree !== (await localGit(pair.dir, ['rev-parse', pair.head + '^{tree}'], signal)).trim()) return;
  if (scan.stdoutPolicy || Object.values(scan.stdoutChecks ?? {}).includes(false)) return;
  const hot = await findHotspot(plan, scan, signal);
  if (!hot) return;
  const { file, name, line } = hot.symbol;
  const why = findings(scan).findings.find((f) => f.where?.file === file && f.where.function === name);
  return {
    file,
    name,
    line: why?.where?.line ?? line,
    share: hot.share,
    calls: hot.calls ?? undefined,
    ...(why ? { cause: why.title.replaceAll('`', ''), try: why.try } : {}),
  };
}

export async function review(
  plan: Plan,
  signal: AbortSignal,
  dryRun = false,
  progress: Progress = () => {},
): Promise<Review> {
  signal.throwIfAborted();
  const report: Review = {
    schema: 1,
    action: 'pr',
    ...plan.range,
    status: 'preview',
    project: plan.policy.project,
    platform: process.platform,
    runs: plan.policy.runs,
    protectedInput: plan.protectedInput,
    omitted: plan.omitted,
    workloads: plan.policy.workloads.map(({ id, maxIncreasePercent }) => ({ id, maxIncreasePercent })),
    checks: [],
  };
  const blocked = (reason: Check['reason']): Review => {
    report.status = 'inconclusive';
    report.checks = report.workloads.map(({ id }) => ({ id, status: 'inconclusive', reason, rows: [] }));
    return report;
  };
  if (dryRun) return report;
  if (plan.protectedInput) return blocked('inputs');
  if (!plan.changed.size || !plan.policy.workloads.length) {
    report.status = 'skipped';
    return report;
  }
  const folder = await mkdtemp(join(tmpdir(), 'fa-pr-'));
  try {
    return await withTemporaryHome(join(folder, 'sessions'), async () => {
      progress('Comparing the pull request with its common ancestor');
      let pair: Pair;
      try {
        pair = await privatePair(plan, folder, signal);
      } catch (error) {
        signal.throwIfAborted();
        return blocked(error instanceof DependencyError ? 'dependency' : 'execution');
      }
      report.checks = await compareAll(pair, plan, pair.head, signal);
      report.status = combined(report.checks);
      const fault = primaryFault(plan, report.checks);
      if (report.status !== 'regression' || !fault) return report;
      report.diagnosis = { id: fault.workload.id, metric: fault.metric };
      progress('Checking first-parent history');
      try {
        report.diagnosis.boundary = await locate(
          plan,
          fault,
          folder,
          AbortSignal.any([signal, AbortSignal.timeout(90000)]),
        );
      } catch {
        signal.throwIfAborted();
      }
      try {
        report.diagnosis.hotspot = await hotspot(plan, pair, fault, progress, signal);
      } catch {
        // The comparison stands without it.
        signal.throwIfAborted();
      }
      return report;
    });
  } finally {
    await rm(folder, { recursive: true, force: true, maxRetries: 5 });
  }
}
