import { existsSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { action } from './commands.js';
import type { Host } from './engine/state.js';
import { checked } from './lazy.js';
import { caps, limitKeys } from './limits.js';
import { planKeys } from './meta.js';
import type { Command, Finding, Options, Progress, Session, View } from './model.js';
import { notFor } from './problems.js';
import { Vault } from './workspace.js';

const workload = ['argv', 'workload', 'script', 'workspace', 'noInfer'];
const checks = ['test', 'build'];
const limits = Object.keys(limitKeys);
/** What each command takes. Anything else is refused by name, before any project code runs. */
const accepted: Record<Command, readonly string[]> = {
  find: [
    ...workload,
    ...checks,
    'scenario',
    'quick',
    'whole',
    'memory',
    'resources',
    'runs',
    'sizes',
    'leaks',
    'resident',
    'inputs',
    'focus',
    'timeout',
    'profileCommand',
  ],
  explain: ['session', 'focus'],
  compare: [
    ...workload,
    ...checks,
    'before',
    'after',
    'force',
    'base',
    'head',
    'findCommit',
    'steps',
    'scenario',
    'goal',
    'growth',
    'slowdown',
    'runs',
    'timeout',
  ],
  check: [
    ...workload,
    ...limits,
    ...planKeys,
    'session',
    'scenario',
    'goal',
    'gain',
    'slowdown',
    'runs',
    'budget',
    'noise',
    'noiseRounds',
  ],
  report: ['session', 'profile', 'all'],
  history: [],
  init: [...workload, ...checks],
  languages: ['language'],
  doctor: [],
};
const has = (o: Options, keys: readonly string[]) =>
  keys.some((key) => o[key as keyof Options] !== undefined && o[key as keyof Options] !== false);
const only = (o: Options, keys: readonly string[]) =>
  Object.fromEntries(Object.entries(o).filter(([key]) => keys.includes(key))) as Options;
const said = (f: Finding) =>
  f.where ? f.where.file + (f.where.line ? ':' + f.where.line : '') : f.label.toLowerCase();

export class Engine implements Host {
  readonly vault: Vault;
  constructor(
    root: string,
    readonly progress: Progress = () => {},
    readonly signal?: AbortSignal,
    inventory = false,
  ) {
    this.vault = new Vault(root, undefined, inventory);
  }

  async execute(command: Command, input: Options = {}): Promise<View> {
    try {
      this.signal?.throwIfAborted();
      const o = checked(input);
      for (const [key, value] of Object.entries(o))
        if (value !== undefined && !accepted[command].includes(key)) throw new Error(notFor(command, key));
      return await this[command](o);
    } catch (error) {
      // Name the person's own files, not the private copy the command ran in.
      if (error instanceof Error && typeof error.message === 'string') {
        const own = this.vault.own(error.message);
        if (own !== error.message)
          try {
            error.message = own;
          } catch {
            // a read-only message stays as it is
          }
      }
      throw error;
    }
  }

  /** Runs something that takes time: one at a time in a project, and noted for the dashboard. */
  private measure(run: () => Promise<View>): Promise<View> {
    return this.vault.locked(async () => {
      const view = await run();
      try {
        const { record } = await import('./studio.js');
        record(this.vault, view);
      } catch {
        this.progress('Could not add this to the list of recent runs.');
      }
      return view;
    });
  }

  private async find(o: Options): Promise<View> {
    if (o.leaks) {
      const { runLeaks } = await import('./leaks/index.js');
      const { leaks: _, ...rest } = o;
      return this.measure(async () => {
        const leaks = await runLeaks(this.vault, rest, this.progress, this.signal);
        return {
          action: 'find',
          leaks,
          outcome: leaks.status === 'growth' ? 'found' : leaks.status === 'stable' ? 'ok' : 'unclear',
          summary: leaks.reason,
        };
      });
    }
    for (const key of ['resident', 'inputs', 'focus', 'timeout'] as const)
      if (o[key] !== undefined) throw new Error(notFor('find', key) + ' It goes with --leaks.');
    if (o.runs !== undefined && !o.resources) throw new Error('--runs goes with --resources in find.');
    if (o.workload && o.argv?.length)
      throw new Error('Give a workload name or a command after --, not both.');
    if (o.whole && (o.profileCommand || o.quick || o.memory))
      throw new Error(
        '--whole times no function, so it does not go with --quick, --memory or --profile-command.',
      );
    if (
      o.scenario &&
      has(o, ['argv', 'script', 'workload', 'workspace', 'profileCommand', 'quick', 'sizes'])
    )
      throw new Error('--scenario starts its own server. Leave out the command.');
    if (o.sizes) return this.sizes(o);
    if (!has(o, [...workload, 'scenario'])) {
      // Without a command, run the obvious one. When there is none, or more than one, say what there is.
      const project = await this.inspect();
      if (!project.workloads.length && !project.benchmark && !project.suggestion)
        return {
          action: 'find',
          root: this.vault.root,
          project,
          outcome: 'needs-input',
          summary: 'Say which command to measure.',
        };
    }
    if (o.scenario) return this.service(o);
    return this.measure(async () => {
      const { resources, runs, ...rest } = o;
      const { scan } = await import('./engine/scanning.js');
      const s = await scan(this, rest);
      const view = await this.found(s);
      if (resources) {
        const { measureResources } = await import('./resources.js');
        view.resources = await measureResources(
          this.vault,
          { ...only(rest, workload), ...(runs ? { runs } : {}) },
          this.progress,
          this.signal,
        );
      }
      return view;
    });
  }
  private async inspect() {
    const { inspectProject } = await import('./ts/project.js');
    return inspectProject(this.vault.root);
  }
  /** What a session found, ready to show. */
  private async found(s: Session): Promise<View> {
    const { findings } = await import('./findings.js');
    const { visibleScan, withCode } = await import('./engine/state.js');
    const found = withCode(findings(s.scan), join(this.vault.dir(s.id), 'base'));
    const top = found.findings[0];
    return {
      action: 'find',
      session: s.id,
      outcome: top ? 'found' : 'ok',
      summary: found.summary,
      found,
      scan: visibleScan(s.scan),
      ...(s.execution ? { execution: s.execution } : {}),
      actions: [
        ...(top
          ? [action('explain', 'Explain the first one, ' + said(top), { session: s.id, focus: '1' })]
          : []),
        action('check', 'After your edit: is it faster, and still right?', { session: s.id }),
      ],
    };
  }
  private async sizes(o: Options): Promise<View> {
    for (const key of Object.keys(o))
      if (!['argv', 'sizes', 'noInfer'].includes(key)) throw new Error(notFor('find --sizes', key));
    const { scaleRequest, scaleSummary } = await import('./scale.js');
    // Refuse a bad request before the project lock or a copy exists.
    const { argv, sizes } = scaleRequest(o);
    return this.measure(async () => {
      const { scale } = await import('./engine/scanning.js');
      const done = await scale(this, argv, sizes, o.noInfer);
      const view = await this.found(done.session);
      return { ...view, scale: done.scale, summary: scaleSummary(done.scale) };
    });
  }
  private async service(o: Options): Promise<View> {
    const { runService, serviceDriver } = await import('./service/index.js');
    return this.measure(async () => {
      const service = await runService(this.vault.root, {
        scenario: o.scenario,
        signal: this.signal,
        progress: this.progress,
      });
      // The same requests once more as a saved session, so an edit can be checked against them.
      const { scan } = await import('./engine/scanning.js');
      const s = await scan(this, { ...o, argv: serviceDriver(o.scenario), whole: true });
      const slowest = service.routes.toSorted((a, b) => b.p95Ms - a.p95Ms)[0];
      return {
        action: 'find',
        session: s.id,
        service,
        outcome: 'found',
        summary: slowest
          ? 'The slowest request is ' +
            slowest.method +
            ' ' +
            slowest.name +
            ': ' +
            slowest.p95Ms.toFixed(1) +
            ' ms at the 95th percentile.'
          : 'The service answered.',
        actions: [action('check', 'After your edit: is it faster, and still right?', { session: s.id })],
      };
    });
  }

  private async explain(o: Options): Promise<View> {
    const s = this.vault.load(o.session);
    const { findings } = await import('./findings.js');
    const { withCode } = await import('./engine/state.js');
    const { explain } = await import('./engine/explain.js');
    const found = withCode(findings(s.scan), join(this.vault.dir(s.id), 'base'));
    const explanation = explain(s.scan, found, o.focus);
    const last = s.attempts.at(-1);
    return {
      action: 'explain',
      session: s.id,
      outcome: 'found',
      summary: explanation.finding?.title ?? explanation.function?.id,
      explanation,
      ...(found.port && explanation.finding?.number === 1 ? { found: { ...found, findings: [] } } : {}),
      ...(last ? { check: last } : {}),
      actions: [action('check', 'After your edit: is it faster, and still right?', { session: s.id })],
    };
  }

  private async compare(o: Options): Promise<View> {
    if (!has(o, ['base', 'head', 'findCommit', 'steps'])) {
      for (const key of Object.keys(o))
        if (!['before', 'after', 'force'].includes(key))
          throw new Error(notFor('compare', key).replace(/\.$/, '') + ' without --base or --find-commit.');
      const { compareSessions, headline } = await import('./compare.js');
      const compare = compareSessions(this.vault, o);
      return { action: 'compare', compare, outcome: 'ok', summary: headline(compare) };
    }
    if (o.before || o.after || o.force)
      throw new Error('Compare two sessions, or two versions with --base and --head. Not both.');
    if (o.findCommit && !o.base)
      throw new Error('--find-commit needs --base with a version that was still fast.');
    if (o.steps && !o.findCommit) throw new Error('--steps goes with --find-commit.');
    const { findCommit, scenario, ...rest } = o;
    if (scenario) {
      if (has(rest, workload)) throw new Error('--scenario starts its own server. Leave out the command.');
      const { serviceDriver } = await import('./service/index.js');
      rest.argv = serviceDriver(scenario);
    }
    const { runRegression } = await import('./regression/index.js');
    return this.measure(async () => {
      const regression = await runRegression(
        this.vault.root,
        findCommit ? 'investigate' : 'guard',
        rest,
        this.progress,
        this.signal,
      );
      return {
        action: 'compare',
        regression,
        outcome:
          regression.status === 'pass'
            ? 'passed'
            : regression.status === 'inconclusive'
              ? 'unclear'
              : 'failed',
        summary: regression.summary,
      };
    });
  }

  private async check(o: Options): Promise<View> {
    if (has(o, [...planKeys])) return this.plan(o);
    if (o.noiseRounds !== undefined && !o.noise) throw new Error('--rounds goes with --noise.');
    if (o.noise) {
      const { measureNoise } = await import('./noise.js');
      const { noiseSummary } = await import('./noise-report.js');
      const { noise: _, ...rest } = o;
      return this.measure(async () => {
        const noise = await measureNoise(this.vault, rest, this.progress, this.signal);
        return { action: 'check', noise, outcome: 'ok', summary: noiseSummary(noise) };
      });
    }
    if (has(o, [...workload, 'scenario'])) {
      // A command and limits: nothing to compare with, only "does it stay under this?".
      if (!Object.keys(caps(o)).length)
        throw new Error(
          'check compares your edit with the last fast find, which already knows the command. Give a command only with a limit, such as --max-memory 512MiB.',
        );
      return this.measure(() => this.within(o));
    }
    const timer = o.budget === undefined ? undefined : AbortSignal.timeout(o.budget * 1000);
    const host: Host = {
      vault: this.vault,
      progress: this.progress,
      signal: timer ? (this.signal ? AbortSignal.any([this.signal, timer]) : timer) : this.signal,
    };
    return this.measure(async () => {
      const s = this.vault.load(o.session);
      const { check } = await import('./engine/check.js');
      try {
        const attempt = await check(host, s, o);
        const v = attempt.verdict!;
        return {
          action: 'check',
          session: s.id,
          check: attempt,
          outcome: v.ok ? 'passed' : v.speed === 'unknown' && v.result !== 'changed' ? 'unclear' : 'failed',
          summary: v.headline,
          actions: v.ok ? [] : [action('explain', 'See the problem again', { session: s.id, focus: '1' })],
        };
      } catch (error) {
        this.signal?.throwIfAborted();
        if (!timer?.aborted) throw error;
        return {
          action: 'check',
          session: s.id,
          outcome: 'unclear',
          summary:
            'The ' + o.budget + ' seconds ran out before there was an answer. Allow more with --budget.',
        };
      }
    });
  }
  /** Measures one command against absolute limits. */
  private async within(o: Options): Promise<View> {
    const { measureResources } = await import('./resources.js');
    const { limitSummary } = await import('./limits.js');
    const resources = await measureResources(this.vault, o, this.progress, this.signal);
    const status = resources.limits?.status;
    return {
      action: 'check',
      resources,
      outcome: status === 'pass' ? 'passed' : status === 'exceeded' ? 'failed' : 'unclear',
      ...(resources.limits ? { summary: limitSummary(resources.limits) } : {}),
    };
  }
  private async plan(o: Options): Promise<View> {
    for (const key of Object.keys(o)) if (!planKeys.has(key)) throw new Error(notFor('check --plan', key));
    const { runChecks } = await import('./checks/index.js');
    return runChecks(this.vault, o, this.signal, async (kind, args, label) => {
      const progress = (text: string) => this.progress(label + ' · ' + text);
      const step = new Engine(this.vault.root, progress, this.signal);
      // The plan already holds the project's lock for all of its steps.
      if (kind === 'resources') {
        if (args.scenario) {
          const { serviceDriver } = await import('./service/index.js');
          const { scenario, ...rest } = args;
          return step.within({ ...rest, argv: serviceDriver(scenario) });
        }
        return step.within(args);
      }
      if (kind === 'leaks') {
        const { runLeaks } = await import('./leaks/index.js');
        return { action: 'find', leaks: await runLeaks(this.vault, args, progress, this.signal) };
      }
      const { scenario, ...rest } = args;
      if (scenario) rest.argv = (await import('./service/index.js')).serviceDriver(scenario);
      const { runRegression } = await import('./regression/index.js');
      return {
        action: 'compare',
        regression: await runRegression(this.vault.root, 'guard', rest, progress, this.signal),
      };
    });
  }

  private async report(o: Options): Promise<View> {
    if (o.all) {
      if (o.session || o.profile)
        throw new Error('--all covers every saved run. Leave out the session and profile.');
      const { studio } = await import('./studio.js');
      const dashboard = studio(this.vault);
      return { action: 'report', dashboard, report: dashboard.path, summary: 'Saved to ' + dashboard.path };
    }
    const s = this.vault.load(o.session);
    const dir = this.vault.dir(s.id);
    if (o.profile) {
      const { writeProfile } = await import('./profile.js');
      const profile = writeProfile(s, dir, o.profile);
      return { action: 'report', session: s.id, profile, summary: 'Saved to ' + profile.path };
    }
    const { report } = await import('./report.js');
    const path = report(s, dir);
    return { action: 'report', session: s.id, report: path, summary: 'Saved to ' + path };
  }
  private async history(_: Options): Promise<View> {
    return (await import('./engine/overview.js')).historyView(this.vault);
  }
  private async init(o: Options): Promise<View> {
    const path = join(this.vault.root, 'fast.toml');
    if (existsSync(path)) throw new Error('fast.toml is already there. Edit that file.');
    const { execution, configText } = await import('./ts/project.js');
    writeFileSync(path, configText(execution(this.vault.root, o, true)), { flag: 'wx' });
    return { action: 'init', message: 'Created fast.toml. fast find now runs the command in it.' };
  }
  private async languages(o: Options): Promise<View> {
    return (await import('./engine/overview.js')).languagesView(this.vault.root, o.language);
  }
  private async doctor(_: Options): Promise<View> {
    return (await import('./engine/overview.js')).doctorView(this.vault.root, this.progress, this.signal);
  }
}
