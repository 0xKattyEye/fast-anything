import { spawn } from 'node:child_process';
import { existsSync, realpathSync } from 'node:fs';
import { basename, dirname, join, relative, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import { printArg } from './commands.js';
import type { Engine } from './engine.js';
import { findings } from './findings.js';
import { type Caps, limitKeys, parseLimit } from './limits.js';
import { labels } from './measurements.js';
import { choose, confirm, isCancel, type MenuItem as Item, MenuInterrupt, text } from './menu.js';
import { commandLabel } from './meta.js';
import type { Action, Command, Options, Session, View } from './model.js';
import { problem } from './problems.js';
import { amber, brandLine, clip, ivory, logo, mint, muted, pct, plain, width, wrap } from './terminal.js';
import { execution, inspectProject } from './ts/project.js';
import { render } from './ui.js';
import { age } from './views/format.js';
import { safe } from './workspace.js';

type Run = (engine: Engine, cmd: Command, options: Options) => Promise<View>;
type Work = { options: Options; label: string; hint: string };

export function parseCommand(value: string) {
  // Preserve Windows paths and quoted empty arguments. No shell expansion.
  const args: string[] = [];
  let quote = '',
    token = '',
    active = false;
  for (let i = 0; i < value.length; i++) {
    const c = value[i]!,
      next = value[i + 1];
    const path = c === '\\' && /(?:[\\/]|^[A-Za-z]:|^\.{1,2}$)/.test(token);
    if (
      c === '\\' &&
      next &&
      ((quote === '"' && next === '"' && !(path && (!value[i + 2] || /\s/.test(value[i + 2]!)))) ||
        (!quote && !path && /\s/.test(next)))
    ) {
      token += next;
      i++;
      active = true;
      continue;
    }
    if (quote) {
      if (c === quote) quote = '';
      else token += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      active = true;
    } else if (/\s/.test(c)) {
      if (active) {
        args.push(token);
        token = '';
        active = false;
      }
    } else {
      if (['|', ';', '&', '<', '>'].includes(c))
        throw new Error('Use a package script for shell operators.');
      token += c;
      active = true;
    }
  }
  if (quote) throw new Error('Close the quoted argument.');
  if (active) args.push(token);
  if (!args[0]) throw new Error('Enter a program and its arguments.');
  return args;
}

async function pick(message: string, items: Item[], back = true, extra: Item[] = [], notes: string[] = []) {
  const shown = back ? [...items, { value: 'back', label: 'Back' }] : items;
  const value = await choose(message, shown, extra, 0, notes);
  return value === 'back' ? undefined : value;
}
// `scenarios: false` leaves the HTTP scenario out, for a command that times a plain command (noise).
export function workloadChoices(project: ReturnType<typeof inspectProject>, scenarios = true) {
  const works: Work[] = project.workloads.map((workload) => ({
    options: { workload },
    label: workload,
    hint: 'fast.toml',
  }));
  const other: Work[] = [];
  if (project.benchmark)
    works.push({
      label: project.benchmark.join(' '),
      hint: 'Standalone benchmark',
      options: { argv: project.benchmark },
    });
  if (project.scenario && scenarios)
    works.push({
      label: 'Local HTTP scenario',
      hint: project.scenario,
      options: { scenario: project.scenario },
    });
  const names = new Map<string, number>();
  for (const name of [...project.workloads, ...project.packages.flatMap((pkg) => pkg.scripts)])
    names.set(name, (names.get(name) ?? 0) + 1);
  for (const pkg of project.packages)
    for (const script of pkg.scripts) {
      const isBench = pkg.benchmarks.includes(script);
      const item = {
        options: { script, workspace: pkg.dir },
        label:
          (names.get(script) ?? 0) > 1 ? (pkg.dir === '.' ? pkg.name : pkg.dir) + ' · ' + script : script,
        hint: pkg.name + (isBench ? ' · benchmark' : ''),
      };
      if (isBench) works.push(item);
      else other.push(item);
    }
  return { works, other };
}
async function workload(root: string, scenarios = true): Promise<Options | undefined> {
  const project = inspectProject(root);
  const { works, other } = workloadChoices(project, scenarios);
  const menu = (items: Work[]) => items.map(({ label, hint }, i) => ({ label, hint, value: String(i) }));
  const quiet = (s: string) => wrap(s).map((line) => '  ' + muted(line));
  const intro =
    works.length || other.length
      ? []
      : quiet('No saved command here. Enter one you normally run in this folder.');
  for (;;) {
    const list = [
      ...menu(works),
      ...(other.length
        ? [{ value: 'other', label: 'Other package scripts', hint: String(other.length) + ' available' }]
        : []),
      { value: 'type', label: 'Enter a command', hint: 'For example, python main.py' },
    ];
    let id = await pick('What should run?', list, true, [], intro);
    if (!id) return;
    let o: Options;
    if (id === 'type') {
      const raw = await text({
        message: 'Enter a command that ends by itself and prints the same result every time',
        placeholder: 'python main.py',
        validate: (value) => {
          try {
            parseCommand(value ?? '');
          } catch (e) {
            return problem(e).error;
          }
        },
      });
      if (isCancel(raw)) continue;
      o = { argv: parseCommand(raw) };
    } else if (id === 'other') {
      id = await pick('Choose a script that ends by itself', menu(other));
      if (!id) continue;
      o = other[Number(id)]!.options;
    } else o = works[Number(id)]!.options;
    const info = o.scenario ? {} : execution(root, o);
    const command =
      '  ' +
      mint('Run') +
      '  ' +
      plain(o.scenario ?? info.argv?.map(printArg).join(' ') ?? 'fast.toml / ' + o.workload);
    const notes = [
      command,
      ...(info.build ? ['  ' + muted('First  ' + plain(info.build.map(printArg).join(' ')))] : []),
      ...quiet(
        'It runs several times in a private copy. Your files stay as they are. Run only code you trust.',
      ),
    ];
    const yes = await confirm({ message: 'Measure it?', initialValue: true, notes });
    if (isCancel(yes) || !yes) continue;
    console.log(command);
    return o;
  }
}

const goals: Item[] = [
  { value: 'speed', label: 'Time' },
  { value: 'memory', label: 'Peak memory' },
  { value: 'cpu', label: 'CPU time' },
  { value: 'gpu', label: 'GPU time', hint: 'the program must be started directly' },
  { value: 'vram', label: 'Video memory', hint: 'the program must be started directly' },
];

async function limitOptions(): Promise<Caps | undefined> {
  const o: Caps = {};
  type Key = keyof typeof limitKeys;
  for (;;) {
    const items: Item[] = (Object.keys(limitKeys) as Key[]).map((key) => {
      const metric = limitKeys[key];
      return {
        value: key,
        label: metric === 'elapsed' ? 'Elapsed time' : labels[metric],
        hint: o[key] ?? 'No limit',
      };
    });
    if (Object.keys(o).length)
      items.unshift({ value: 'done', label: 'Continue with these limits', hint: 'Checked on every run' });
    const choice = await pick('What should stay within limits?', items);
    if (!choice) return;
    if (choice === 'done') return o;
    const key = choice as Key;
    const time = ['maxTime', 'maxCpu', 'maxGpu'].includes(key);
    const raw = await text({
      message:
        'Maximum per run · ' +
        (time ? 'use ms or s' : 'use B, MB, MiB, GB or GiB') +
        (o[key] ? ' · type off to remove' : ''),
      placeholder: time ? '500ms' : '512MiB',
      defaultValue: o[key],
      validate(v) {
        if (v === 'off') return;
        try {
          parseLimit(key, v);
        } catch (e) {
          return problem(e).error;
        }
      },
    });
    if (isCancel(raw)) continue;
    if (raw === 'off') delete o[key];
    else o[key] = raw;
  }
}
function inRepository(root: string) {
  for (let dir = root; ; dir = dirname(dir)) {
    if (existsSync(join(dir, '.git'))) return true;
    if (dirname(dir) === dir) return false;
  }
}
type Available = {
  git: boolean;
  scenario: boolean;
  plan: boolean;
  compare: boolean;
};
/** The menu: the four things this tool does first, everything else under "More". */
export function homeFor(saved: Session | undefined, available: Available) {
  const top = saved && findings(saved.scan).findings[0];
  const home: Item[] = [
    {
      value: 'find',
      label: 'Find what is slow',
      hint: 'Run a command and list its problems',
      keywords: 'scan profile measure slow bottleneck speed',
    },
    ...(top
      ? [
          {
            value: 'explain',
            label: 'Explain a problem',
            hint: clip(pct(top.share) + '  ' + top.label, 40),
            keywords: 'why cause line function',
          },
        ]
      : []),
    ...(saved
      ? [
          {
            value: 'check',
            label: 'Check my edit',
            hint: 'Is it faster, and still right?',
            keywords: 'verify test faster result',
          },
        ]
      : []),
    ...(available.git || available.compare
      ? [
          {
            value: 'compare',
            label: 'See what got slower',
            hint: 'Two runs, two versions, or the commit',
            keywords: 'regression git commit history before after',
          },
        ]
      : []),
    { value: 'more', label: 'More', hint: 'Memory, limits, report and setup' },
    { value: 'quit', label: 'Quit' },
  ];
  const more: Item[] = [
    {
      value: 'resources',
      label: 'Measure memory, CPU, disk and GPU',
      hint: 'Several runs of a command',
      keywords: 'resources ram io usage',
    },
    {
      value: 'leaks',
      label: 'Check for memory leaks',
      hint: 'Does memory keep growing?',
      keywords: 'growth heap',
    },
    {
      value: 'sizes',
      label: 'See what grows with the input',
      hint: 'Same command, bigger input',
      keywords: 'scale quadratic complexity',
    },
    ...(available.scenario
      ? [{ value: 'service', label: 'Measure the local HTTP service', hint: 'fast-service.json' }]
      : []),
    {
      value: 'limits',
      label: 'Check a command against limits',
      hint: 'Time, memory, CPU, disk',
      keywords: 'budget maximum ceiling',
    },
    ...(available.plan
      ? [{ value: 'plan', label: 'Run the project checks', hint: 'fast-checks.json' }]
      : []),
    {
      value: 'noise',
      label: 'See how steady this computer is',
      hint: 'The smallest change that can be seen',
      keywords: 'noise variance',
    },
    ...(saved
      ? [
          { value: 'report', label: 'Write a report', hint: 'One page to read offline' },
          { value: 'dashboard', label: 'Write a page with every run', hint: 'All the saved runs' },
          { value: 'history', label: 'Go back to an earlier run', hint: 'Choose a saved one' },
        ]
      : []),
    { value: 'init', label: 'Save a command in fast.toml', hint: 'So that fast find needs no arguments' },
    { value: 'languages', label: 'Languages', hint: 'What find can say for each' },
    { value: 'doctor', label: 'Check the installation' },
  ];
  return { home, more };
}

async function leakTarget(root: string): Promise<Options | undefined> {
  const menu: Item[] = [];
  if (existsSync(join(root, 'fast-leaks.json')))
    menu.push({ value: 'function', label: 'Check the configured function', hint: 'fast-leaks.json' });
  if (existsSync(join(root, 'fast-service.json')))
    menu.push(
      { value: 'service', label: 'Check the local server', hint: 'fast-service.json' },
      { value: 'resident', label: 'Measure process memory', hint: 'Direct server process only' },
    );
  const intro = menu.length
    ? []
    : ['  ' + muted('Choose an exported function and a file with example arguments.')];
  menu.push({ value: 'manual', label: 'Choose a function', hint: 'Node.js or Python' });
  for (;;) {
    const choice = await pick('What should we repeat?', menu, true, [], intro);
    if (!choice) return;
    const o: Options = {};
    if (choice === 'service' || choice === 'resident') {
      o.scenario = 'fast-service.json';
      if (choice === 'resident') o.resident = true;
    } else if (choice === 'manual') {
      const focus = await text({
        message: 'Source file and function name',
        placeholder: 'app.mjs::processRequest',
        validate: (v) =>
          /^.+::[\w$]+$/.test(v ?? '') ? undefined : 'Use file::function, for example app.py::summarize.',
      });
      if (isCancel(focus)) continue;
      const path = await text({
        message: 'JSON file of example arguments, such as [[1], [2]]',
        defaultValue: 'cases.json',
        validate: (v) =>
          v && existsSync(join(root, v)) ? undefined : 'Enter a JSON path inside the project.',
      });
      if (isCancel(path)) continue;
      o.focus = focus.trim();
      o.inputs = path.trim();
    }
    const notes = wrap('Use trusted code and disposable data. We repeat the same work after warmup.').map(
      (line) => '  ' + muted(line),
    );
    const yes = await confirm({ message: 'Repeat it in two private copies?', initialValue: true, notes });
    if (!isCancel(yes) && yes) return o;
  }
}

export function projectHeader(root: string, recent: number) {
  const project = basename(root) || root;
  const w = width();
  const context: string[] = [];
  if (existsSync(join(root, 'fast.toml'))) context.push('fast.toml');
  if (existsSync(join(root, 'fast-service.json'))) context.push('HTTP service');
  if (existsSync(join(root, 'fast-leaks.json'))) context.push('Memory check');
  if (recent) context.push(recent + (recent === 1 ? ' saved run' : ' saved runs'));
  const parent = dirname(root);
  const short = parent.length > w - 5 ? '…' + sep + basename(parent) + sep + project : root;
  return [
    (process.stdout.rows ?? 24) >= 24
      ? logo(project, true, short).trimEnd() + '\n'
      : '\n' + brandLine(project) + '\n  ' + muted(clip(short, w - 4)),
    ...(context.length ? ['  ' + mint(clip(context.join('  ·  '), w - 4))] : []),
    ...(!recent && (process.stdout.rows ?? 24) >= 20
      ? wrap('Start with a command you run in this folder.').map((line) => '  ' + ivory(line))
      : []),
    '',
  ].join('\n');
}

export function reportFile(home: string, path: string) {
  const rel = relative(home, path).split(sep).join('/');
  if (!/^(studio\.html|[a-z0-9-]{1,48}\/report\.html)$/.test(rel))
    throw new Error('Choose a local Fast Anything report.');
  return realpathSync(safe(home, rel));
}

async function openDocument(file: string) {
  const windows = process.platform === 'win32';
  const program = windows
    ? join(process.env.SystemRoot ?? 'C:\\Windows', 'explorer.exe')
    : process.platform === 'darwin'
      ? 'open'
      : 'xdg-open';
  await new Promise<void>((resolve, reject) => {
    const child = spawn(program, [windows ? file : pathToFileURL(file).href], {
      windowsHide: true,
      stdio: 'ignore',
      shell: false,
    });
    child.once('error', reject);
    child.once('spawn', () => {
      child.unref();
      resolve();
    });
  });
}

/** What to do with a result: go on, open the page, see everything. */
async function afterwards(engine: Engine, v: View): Promise<Action | 'quit' | undefined> {
  const path = v.dashboard?.path ?? v.report;
  const next = (v.actions ?? []).filter((a) => a.command !== 'check' || v.action === 'explain');
  const items: Item[] = [
    ...next.map((a, i) => ({ value: 'next-' + i, label: a.title })),
    ...(path ? [{ value: 'open', label: 'Open it in the browser' }] : []),
    ...(v.found || v.explanation || v.check || v.resources || v.leaks || v.regression || v.scale
      ? [{ value: 'details', label: 'Show everything that was measured' }]
      : []),
  ];
  if (!items.length) return;
  items.push({ value: 'home', label: 'Back to the menu' }, { value: 'quit', label: 'Quit' });
  for (;;) {
    // Keep the result visible above the choices on short screens.
    const choice = await choose('What next?', items, [], 10);
    if (choice?.startsWith('next-')) return next[Number(choice.slice(5))];
    if (choice === 'open' && path) {
      try {
        await openDocument(reportFile(engine.vault.home, path));
      } catch {
        console.log('  ' + amber('Open it by hand') + '\n  ' + plain(path));
      }
    } else if (choice === 'details') {
      const message = v.regression
        ? (await import('./regression/index.js')).renderRegression(v.regression, true)
        : v.service
          ? (await import('./service/index.js')).renderService(v.service, true)
          : v.message;
      console.log(render({ ...v, root: engine.vault.root, ...(message ? { message } : {}) }, true, true));
    } else return choice === 'quit' ? 'quit' : undefined;
  }
}

async function comparison(root: string, available: Available): Promise<Options | undefined> {
  const kind = await pick('What should be compared?', [
    ...(available.compare
      ? [{ value: 'runs', label: 'The last two runs of find', hint: 'Runs nothing' }]
      : []),
    ...(available.git
      ? [
          { value: 'version', label: 'My files with an earlier version', hint: 'Runs both now' },
          { value: 'commit', label: 'Find the commit that slowed it', hint: 'Searches the Git history' },
        ]
      : []),
  ]);
  if (!kind) return;
  if (kind === 'runs') return {};
  const base = await text({
    message:
      kind === 'version'
        ? 'Which earlier version? A commit, a tag or a branch'
        : 'A version that was still fast',
    ...(kind === 'version' ? { defaultValue: 'HEAD' } : { placeholder: 'v1.2.0' }),
  });
  if (isCancel(base) || !base.trim()) return;
  const goal = await pick('What must not get worse?', goals);
  if (!goal) return;
  const what = await workload(root);
  return (
    what && {
      ...what,
      base: base.trim(),
      goal: goal as Options['goal'],
      ...(kind === 'commit' ? { findCommit: true } : {}),
    }
  );
}
async function growth(): Promise<Options | undefined> {
  const raw = await text({
    message: 'Enter the command, with {n} where the size of the input goes',
    placeholder: 'python main.py {n}',
    validate: (value) => {
      try {
        if (!parseCommand(value).some((part) => part.includes('{n}'))) return 'Write {n} in the command.';
      } catch (e) {
        return problem(e).error;
      }
    },
  });
  if (isCancel(raw)) return;
  const sizes = await text({
    message: 'Which sizes? At least three, the largest four times the smallest or more',
    defaultValue: '1000,2000,4000',
    validate: (value) =>
      /^\s*\d+(\s*,\s*\d+){2,7}\s*$/.test(value) ? undefined : 'For example 1000,2000,4000.',
  });
  if (isCancel(sizes)) return;
  return { argv: parseCommand(raw), sizes: sizes.split(',').map(Number) };
}

/** What to run for a choice of the menu, or nothing when the person went back. */
async function requestFor(
  e: Engine,
  choice: string,
  saved: Session | undefined,
  available: Available,
): Promise<{ command: Command; options: Options } | undefined> {
  const root = e.vault.root;
  const own = (command: Command, options: Options | undefined) => options && { command, options };
  const session = saved ? { session: saved.id } : {};
  switch (choice) {
    case 'find':
      return own('find', await workload(root));
    case 'explain': {
      const rows = findings(saved!.scan).findings;
      const focus = await pick(
        'Which problem?',
        rows.map((f) => ({
          value: String(f.number),
          label: clip(f.title.replaceAll('`', ''), 60),
          hint: pct(f.share) + ' · ' + f.label,
        })),
      );
      return own('explain', focus ? { ...session, focus } : undefined);
    }
    case 'check': {
      const goal = await pick('What did you want to improve?', goals);
      return own(
        'check',
        goal ? { ...session, ...(goal === 'speed' ? {} : { goal: goal as Options['goal'] }) } : undefined,
      );
    }
    case 'compare':
      return own('compare', await comparison(root, available));
    case 'resources': {
      const what = await workload(root, false);
      return own('find', what && { ...what, resources: true });
    }
    case 'leaks': {
      const what = await leakTarget(root);
      return own('find', what && { ...what, leaks: true });
    }
    case 'sizes':
      return own('find', await growth());
    case 'service': {
      const yes = await confirm({
        message: 'Start the server in fast-service.json in this folder? What it writes stays.',
        initialValue: false,
      });
      return own('find', yes === true ? { scenario: 'fast-service.json' } : undefined);
    }
    case 'limits': {
      const limits = await limitOptions();
      const what = limits && (await workload(root));
      return own('check', what && { ...what, ...limits });
    }
    case 'noise': {
      const what = await workload(root, false);
      return own('check', what && { ...what, noise: true });
    }
    case 'init': {
      const what = await workload(root, false);
      return own('init', what);
    }
    case 'report':
      return own('report', session);
    case 'dashboard':
      return own('report', { all: true });
    default:
      return own(choice as Command, {});
  }
}

export async function consoleUI(e: Engine, run: Run) {
  const root = e.vault.root;
  console.log(projectHeader(root, e.vault.list().length));
  let session: string | undefined;
  let next: Action | undefined;
  for (;;) {
    const recent = e.vault.list();
    if (!session || !recent.includes(session)) session = recent[0];
    let saved: Session | undefined;
    if (session)
      try {
        saved = e.vault.load(session);
      } catch {
        console.log('  ' + amber('Could not read the last run. You can start a new one.'));
      }
    const available: Available = {
      git: inRepository(root),
      scenario: existsSync(join(root, 'fast-service.json')),
      plan: existsSync(join(root, 'fast-checks.json')),
      compare: recent.length >= 2,
    };
    try {
      let request: { command: Command; options: Options } | undefined;
      if (next) {
        request = { command: next.command, options: next.args };
        next = undefined;
      } else {
        const { home, more } = homeFor(saved, available);
        let choice = await pick(
          saved
            ? 'Last run · ' + clip(commandLabel(saved.scan.command), width() - 17)
            : 'What would you like to do?',
          home,
          false,
          more,
        );
        if (choice === 'more') choice = await pick('More', more);
        else if (!choice) {
          const yes = await confirm({ message: 'Quit Fast Anything?', initialValue: true });
          if (!isCancel(yes) && yes) return;
          continue;
        }
        if (choice === 'quit') return;
        if (!choice) continue;
        if (choice === 'history') {
          const rows = (await e.execute('history')).history!;
          const key = await pick(
            'Choose a run',
            rows.map((s) => ({
              value: s.id,
              label: clip(commandLabel(s.command), 60),
              hint: age(s.created) + ' · ' + s.id.slice(-5),
            })),
          );
          if (key) session = key;
          continue;
        }
        if (choice === 'plan') {
          await run(e, 'check', { plan: 'fast-checks.json', dryRun: true });
          const yes = await confirm({ message: 'Run these checks?', initialValue: false });
          if (yes !== true) continue;
          request = { command: 'check', options: { plan: 'fast-checks.json' } };
        } else request = await requestFor(e, choice, saved, available);
      }
      if (!request) continue;
      const view = await run(e, request.command, request.options);
      if (view.session) session = view.session;
      const then = await afterwards(e, view);
      if (then === 'quit') return;
      next = then;
    } catch (error) {
      if (error instanceof MenuInterrupt) throw error;
      const failure = problem(error);
      console.log('\n  ' + amber(clip(failure.error.split('\n')[0]!, width() - 4)));
      for (const line of failure.error.split('\n').slice(1, 8)) console.log('  ' + muted(clip(line)));
      if (failure.hint) for (const line of wrap(failure.hint)) console.log('  ' + muted(line));
      console.log('');
    }
  }
}
