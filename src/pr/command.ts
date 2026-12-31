import { readFileSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { z } from 'zod';
import { renderReview } from './report.js';
import { planReview, validSHA } from './revisions.js';
import { review, type Review } from './review.js';

const identity = z.object({ id: z.number().int().positive(), login: z.string().min(1) });
const repo = z.object({
  id: z.number().int().positive(),
  private: z.literal(true),
  full_name: z.string().min(1),
  owner: identity,
});
const revision = z.object({
  sha: z.string().refine(validSHA),
  repo: z.object({ id: z.number().int().positive() }),
});
const eventSchema = z.object({
  action: z.enum(['opened', 'reopened', 'synchronize', 'ready_for_review']),
  repository: repo,
  sender: identity,
  pull_request: z.object({ user: identity, base: revision, head: revision }),
});

export function githubRange(value: unknown, env: NodeJS.ProcessEnv) {
  const event = eventSchema.safeParse(value);
  const deny = () => new Error('Expected an owner-triggered pull request in the same private repository.');
  if (!event.success || env.GITHUB_EVENT_NAME !== 'pull_request') throw deny();
  const { repository: r, pull_request: p, sender } = event.data;
  if (
    String(r.id) !== env.GITHUB_REPOSITORY_ID ||
    r.full_name !== env.GITHUB_REPOSITORY ||
    r.id !== p.head.repo.id ||
    r.id !== p.base.repo.id ||
    sender.id !== r.owner.id ||
    p.user.id !== r.owner.id ||
    sender.login !== r.owner.login ||
    p.user.login !== r.owner.login ||
    r.owner.login !== env.GITHUB_ACTOR ||
    r.owner.login !== env.GITHUB_TRIGGERING_ACTOR
  )
    throw deny();
  return { base: p.base.sha, head: p.head.sha };
}

function eventRange() {
  let value: unknown;
  try {
    const path = process.env.GITHUB_EVENT_PATH!;
    if (!path || statSync(path).size > 8 * 1024 * 1024) throw new Error();
    value = JSON.parse(readFileSync(path, 'utf8'));
  } catch {
    throw new Error('Missing or invalid GitHub pull request event.');
  }
  return githubRange(value, process.env);
}

export const exitFor = (status: Review['status']) =>
  ['preview', 'skipped', 'pass'].includes(status) ? 0 : 3;
export async function runPR(args: string[]) {
  const {
    values: f,
    positionals,
    tokens,
  } = parseArgs({
    args,
    tokens: true,
    allowPositionals: true,
    strict: true,
    options: {
      cwd: { type: 'string' },
      base: { type: 'string' },
      head: { type: 'string' },
      github: { type: 'boolean' },
      markdown: { type: 'boolean' },
      'dry-run': { type: 'boolean' },
      json: { type: 'boolean' },
      details: { type: 'boolean' },
    },
  });
  const names = tokens.flatMap((t) => (t.kind === 'option' ? [t.name] : []));
  if (
    positionals.length !== 1 ||
    positionals[0] !== 'pr' ||
    names.length !== new Set(names).size ||
    args.includes('--')
  )
    throw new Error('Use pr with one value per option. Workloads come from .github/fast-anything.json.');
  const json = f.json;
  if (json && f.markdown) throw new Error('Choose Markdown or JSON output.');
  if (f.github ? f.base !== undefined || f.head !== undefined : !f.base || !f.head)
    throw new Error('Choose --base REF and --head REF together, or use --github.');
  const refs = f.github ? eventRange() : { base: f.base!, head: f.head! };
  const controller = new AbortController();
  const cancel = () => controller.abort();
  const timeout = AbortSignal.timeout(8 * 60 * 1000);
  const signal = AbortSignal.any([controller.signal, timeout]);
  process.once('SIGINT', cancel);
  process.once('SIGTERM', cancel);
  try {
    const plan = await planReview(resolve(f.cwd ?? '.'), refs.base, refs.head, signal);
    if (f.github && (plan.range.base !== refs.base || plan.range.head !== refs.head))
      throw new Error('GitHub commits do not match the checkout.');
    const report = await review(plan, signal, f['dry-run'], (message) => {
      if (!json && !f.markdown && process.stderr.isTTY) console.error('  · ' + message);
    });
    signal.throwIfAborted();
    if (!json || !f.details)
      for (const check of report.checks) for (const row of check.rows) delete row.samples;
    console.log(json ? JSON.stringify(report) : renderReview(report, !!f.markdown, !!f.details));
    return exitFor(report.status);
  } catch (error) {
    if (controller.signal.aborted) throw new Error('Operation cancelled.');
    if (timeout.aborted)
      throw new Error('Review exceeded eight minutes. Reduce the workload or the run count.');
    if (f.github)
      throw new Error(
        'Could not complete the private review. Check the event, base policy and Git history.',
      );
    throw error;
  } finally {
    process.off('SIGINT', cancel);
    process.off('SIGTERM', cancel);
  }
}
