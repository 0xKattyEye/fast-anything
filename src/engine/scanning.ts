import type { Options, Scan, Session } from '../model.js';
import { errorText, worker } from '../system.js';
import { integrate } from '../languages.js';
import { diagnoseExcludedProgram, ignoredFile } from '../ignored.js';

import { saveLibraries, snapshot } from '../checkout.js';
import { cargoBuild, useBuilt } from '../ts/built.js';
import { rebuildHint, version } from '../meta.js';
import type { Host } from './state.js';

export async function scan(engine: Host, o: Options) {
  const v = engine.vault;
  const { execution, configuredBuild, workloadCommand, needsCargo } = await import('../ts/project.js');
  const selected = execution(v.root, o);
  if (selected.script) engine.progress('Package script · ' + selected.script + ' in ' + selected.workspace);
  engine.progress('Snapshotting project');
  const start = performance.now();
  const taken = await snapshot(v, engine.progress, engine.signal, needsCargo(v.root, selected, o.workload));
  const snapshotMs = Math.round(performance.now() - start);
  try {
    const s = await profile(engine, taken, selected, o, snapshotMs);
    await saveLibraries(v, taken, s.scan, engine.progress, engine.signal);
    engine.signal?.throwIfAborted();
    v.save(s);
    return s;
  } catch (error) {
    if (error instanceof Error && !engine.signal?.aborted) {
      try {
        const program =
          /^cannot find the program /i.test(error.message) &&
          diagnoseExcludedProgram(
            v.root,
            taken.base,
            error.message,
            !!selected.build?.length || configuredBuild(taken.base),
            selected.argv?.[0] ?? workloadCommand(taken.base, o.workload)?.[0],
          );
        const lacks = !program && ignoredFile(error.message, v.root, taken.base);
        if (program) error = new Error(program, { cause: error });
        else if (lacks)
          error = new Error(
            error.message +
              '\n' +
              lacks.file +
              ' is in your project, but ' +
              (lacks.submodule ? 'in a repository of its own' : 'Git ignores it') +
              ', so the private copy does not have it.',
            { cause: error },
          );
      } catch {
        // A file can disappear during diagnosis. Keep the original error and clean up normally.
      }
    }
    // No session was saved, so nothing can refer to this private copy of the project.
    // A cleanup problem must not hide why the scan failed.
    if (taken.loan) await saveLibraries(v, taken, undefined, engine.progress).catch(() => {});
    await v.discardPending(taken.id).catch(() => {});
    throw error;
  }
}
async function profile(
  engine: Host,
  taken: Awaited<ReturnType<typeof snapshot>>,
  selected: import('../ts/project.js').Execution,
  o: Options,
  snapshotMs: number,
  progress = engine.progress,
  // Sample the profile more often. Scale asks for it, because its smallest sizes are short runs.
  dense = false,
): Promise<Session> {
  const v = engine.vault;
  const { id, base, state, tree, modules, commit } = taken;
  const snap = performance.now();
  useBuilt(v.root, base, selected, o.workload);
  const scan = await worker<Scan>(
    {
      op: 'scan',
      jsLinks: modules,
      base,
      state,
      argv: selected.argv,
      workload: o.workload,
      test: selected.test,
      jsBuild: selected.build,
      jsCheck: selected.typecheck,
      jsImports: selected.imports,
      jsConfig: selected.config,
      goal: o.goal === 'memory' ? 'memory' : undefined,
      alloc: o.memory || o.goal === 'memory' || undefined,
      quick: o.quick,
      dense: dense || undefined,
      whole: o.whole,
      profileCommand: o.profileCommand,
    },
    progress,
    engine.signal,
  );
  const measured = performance.now();
  // A compiled program runs under a name of ours. People know it by the command they typed.
  if ((selected.prebuilt || /^\S*\bfa-program(\.exe)?(\s|$)/.test(scan.command)) && o.argv)
    scan.command = o.argv.join(' ');
  if (selected.prebuilt) {
    scan.prebuilt = true;
    if (!scan.notes.some((note) => note.includes('built before the scan')))
      scan.notes.unshift('The launched program was built before the scan. ' + rebuildHint);
  }
  integrate(scan, base, o.scenario);
  // useBuilt hands the worker an absolute path. Only the original relative
  // path tells us this looks like a Cargo target. Never guess its build flags.
  if (
    selected.prebuilt &&
    !o.whole &&
    !o.profileCommand &&
    scan.level === 'workload' &&
    cargoBuild(v.root, [selected.prebuilt]) &&
    !scan.notes.some((note) => note.includes('No Cargo build is known'))
  )
    scan.notes.unshift(
      'No function was timed. No Cargo build is known for this executable. Set checks.build in fast.toml before profiling its functions.',
    );
  if (selected.testWarning && !scan.tests) scan.notes.unshift(selected.testWarning);
  if (scan.built && scan.level === 'replay') {
    progress('Resolving generated modules to their TypeScript sources');
    const { mapEmitted } = await import('../ts/emitted.js');
    mapEmitted(scan, base);
  }
  scan.phases = {
    snapshotMs,
    workerMs: Math.round(measured - snap),
    analysisMs: Math.round(performance.now() - measured),
  };
  return {
    id,
    engine: version,
    commit,
    modules,
    tree,
    root: v.root,
    created: new Date().toISOString(),
    request: o,
    execution: selected,
    scan,
    attempts: [],
  };
}
// Profile the same command at several input sizes in one snapshot. The run at the largest
// size is saved as a normal session, so explain and check can follow.
export async function scale(engine: Host, argv: string[], sizes: number[], noInfer?: boolean) {
  const v = engine.vault;
  const { fasterScan, scaleReport, withSize } = await import('../scale.js');
  const { execution, needsCargo } = await import('../ts/project.js');
  const selected = execution(v.root, { argv, noInfer });
  engine.progress('Snapshotting project');
  const start = performance.now();
  const taken = await snapshot(v, engine.progress, engine.signal, needsCargo(v.root, selected)).catch(
    (error) => {
      // The usual hint is to try --whole, which has no functions to compare across sizes.
      if (/No source files found/.test(errorText(error)))
        throw new Error(
          'The folder has no source code to profile: ' +
            v.root +
            '. Run it from the project that holds the code the command runs.',
        );
      throw error;
    },
  );
  const snapshotMs = Math.round(performance.now() - start);
  try {
    const scans: Scan[] = [];
    const again: { size: number; scan: Scan }[] = [];
    const largest = sizes.at(-1)!;
    let last: Session | undefined;
    // The sampled scan is the cheapest one with per-function times. The worker offers it for
    // Python, JavaScript and TypeScript and says so for anything else.
    let quick = true;
    const named = (size: number, error: unknown) =>
      engine.signal?.aborted ? error : new Error('At n = ' + size + ': ' + errorText(error));
    const measure = async (size: number, step: string) => {
      const progress = (text: string) => engine.progress(text + ' · ' + step);
      const run = (fast: boolean) =>
        profile(
          engine,
          taken,
          { ...selected, argv: withSize(argv, size) },
          {
            argv: withSize(argv, size),
            ...(noInfer ? { noInfer: true } : {}),
            ...(fast ? { quick: true } : {}),
          },
          snapshotMs,
          progress,
          true,
        );
      // A failure says which size it came from. A command that dies only at the largest size
      // is the usual cause, and the error alone would not show it.
      try {
        return await run(quick);
      } catch (error) {
        if (!quick || engine.signal?.aborted || !/--quick requires/.test(errorText(error)))
          throw named(size, error);
        quick = false;
        return await run(false).catch((second) => {
          throw named(size, second);
        });
      }
    };
    for (const [i, size] of sizes.entries()) {
      last = await measure(size, 'size ' + (i + 1) + ' of ' + sizes.length + ' · n = ' + size);
      scans.push(last.scan);
    }
    // The smallest and the largest size run once more, after everything else. Two runs of one
    // size show how much a run varies on this machine, and a cold start shows in the first one.
    let saved = last!;
    for (const size of [sizes[0]!, largest]) {
      const repeat = await measure(size, 'again · n = ' + size);
      again.push({ size, scan: repeat.scan });
      if (size === largest && fasterScan(saved.scan, repeat.scan) === repeat.scan) saved = repeat;
    }
    engine.signal?.throwIfAborted();
    await saveLibraries(v, taken, saved.scan, engine.progress, engine.signal);
    engine.signal?.throwIfAborted();
    const scale = scaleReport(sizes, argv, scans, again);
    v.save(saved);
    return { session: saved, scale };
  } catch (error) {
    if (taken.loan) await saveLibraries(v, taken, undefined, engine.progress).catch(() => {});
    await v.discardPending(taken.id).catch(() => {});
    throw error;
  }
}
