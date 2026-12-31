#!/usr/bin/env node
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { answer, exitCode } from './answer.js';
import { forProject, fractionFromPercent, printArg } from './commands.js';
import { help, helpData } from './help.js';
import { limitFlags, limitFlag, limitKeys } from './limits.js';
import { commands, inventory, version } from './meta.js';
import type { Command, Options, View } from './model.js';
import { noiseLimits } from './noise-report.js';
import { accepts, formerCommand, problem } from './problems.js';
import { activity, spinner } from './progress.js';

const args = process.argv.slice(2);
const split = args.indexOf('--');
const flags = split < 0 ? args : args.slice(0, split);
const argv = split < 0 ? undefined : args.slice(split + 1);
const json = flags.includes('--json');
const details = flags.includes('--details');
// The command the person typed, for hints that point at its help.
const named = flags.find((a) => [...commands, 'mcp', 'pr'].includes(a));
const strings = [
  ...limitFlags,
  'cwd',
  'config',
  'only',
  'plan-hash',
  'script',
  'workspace',
  'session',
  'profile',
  'workload',
  'focus',
  'runs',
  'gain',
  'rounds',
  'test',
  'build',
  'profile-command',
  'inputs',
  'scenario',
  'base',
  'head',
  'steps',
  'timeout',
  'max-slowdown',
  'max-growth',
  'budget',
  'goal',
  'sizes',
];
const booleans = [
  'plan',
  'dry-run',
  'github',
  'markdown',
  'quick',
  'force',
  'whole',
  'memory',
  'resources',
  'leaks',
  'resident',
  'find-commit',
  'noise',
  'all',
  'no-infer',
  'json',
  'details',
  'help',
  'version',
];
const camel = (flag: string) => flag.replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
// In PowerShell `--sizes 100,200,400` reaches a script as one value with spaces in it.
const list = (value: unknown) =>
  String(value)
    .trim()
    .split(/\s*,\s*|\s+/);

// node:util words its parser mistakes for programmers. Say them as this tool does: the option, what it takes.
function plain(error: unknown) {
  const code = (error as { code?: string } | undefined)?.code;
  const text = error instanceof Error ? error.message : String(error);
  if (code === 'ERR_PARSE_ARGS_UNKNOWN_OPTION')
    return new Error('Unknown option ' + (/'(-[^']+)'/.exec(text)?.[1] ?? '') + '.');
  const flag = /'(?:-[a-z], )?--([a-z-]+)/.exec(text)?.[1];
  if (code === 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE' && flag) {
    if (/does not take an argument/.test(text)) return new Error('--' + flag + ' takes no value.');
    return new Error(
      '--' +
        flag +
        ' needs ' +
        (accepts(flag) ?? 'a value') +
        ' (a value that starts with - is written --' +
        flag +
        '=VALUE).',
    );
  }
  return error;
}
function read() {
  const defs: Record<string, { type: 'boolean' | 'string'; short?: string }> = {};
  for (const k of strings) defs[k] = { type: 'string' };
  for (const k of booleans) defs[k] = { type: 'boolean' };
  defs.help!.short = 'h';
  defs.version!.short = 'v';
  try {
    return parseArgs({ args: flags, options: defs, allowPositionals: true, strict: true });
  } catch (error) {
    const said = plain(error) as Error;
    // With its -- gone, the options of the command to measure look like unknown options of fast.
    if (
      process.platform === 'win32' &&
      split < 0 &&
      said.message.startsWith('Unknown option') &&
      parseArgs({ args: flags, options: defs, allowPositionals: true, strict: false }).positionals.length >
        1
    )
      said.message += ' If it belongs to your command, write "--" first: PowerShell drops a bare --.';
    throw said;
  }
}
function commandList(flag: string, value: unknown) {
  let parsed: unknown;
  try {
    parsed = JSON.parse(String(value));
  } catch {
    // The rule below says what it has to look like.
  }
  if (!Array.isArray(parsed) || !parsed.length || !parsed.every((x) => typeof x === 'string'))
    throw new Error(
      '--' + flag + ' needs a program and its arguments as JSON, such as \'["npm","test"]\'.',
    );
  return parsed as string[];
}
/** The words after the command, which mean something else for each of them. */
function words(name: string, rest: string[], input: Record<string, unknown>) {
  if (name === 'compare') {
    if (rest.length > 2)
      throw new Error(
        'compare takes at most two session IDs, BEFORE and AFTER. Join the runs of one side with commas.',
      );
    if (rest[0]) input.before = list(rest[0]).join(',');
    if (rest[1]) input.after = list(rest[1]).join(',');
  } else if (['explain', 'languages'].includes(name) || (name === 'check' && input.plan)) {
    if (rest.length > 1) throw new Error('fast ' + name + ' takes at most one name.');
    if (rest[0]) input[name === 'explain' ? 'focus' : name === 'languages' ? 'language' : 'plan'] = rest[0];
  } else if (rest.length)
    throw new Error(
      'Put -- before the command to measure, e.g. ' +
        ['fast', name, '--', ...rest].map(printArg).join(' ') +
        (process.platform === 'win32' ? '. PowerShell drops a bare --, so keep the quotes.' : ''),
    );
}
function parse() {
  const { values: f, positionals } = read();
  if (f.cwd !== undefined && !String(f.cwd).trim()) throw new Error('--cwd needs a folder path.');
  const root = resolve(String(f.cwd ?? '.'));
  if (f.version) {
    console.log(json ? JSON.stringify({ version }) : version);
    return;
  }
  if (f.help || positionals[0] === 'help') {
    const topic = positionals[0] === 'help' ? positionals[1] : positionals[0];
    console.log(json ? JSON.stringify(helpData(topic)) : help(topic));
    return;
  }
  const [typed, ...rest] = positionals;
  if (typed === 'pr') return { name: 'pr', root, input: {} };
  if (f.github || f.markdown) throw new Error('Use --github or --markdown with fast pr.');
  if (argv && !argv.length) throw new Error('Add a program and its arguments after --.');

  const input: Record<string, unknown> = {};
  for (const key of strings)
    if (key !== 'cwd' && key !== 'config' && f[key] !== undefined) input[camel(key)] = f[key];
  for (const key of booleans)
    if (f[key] && !['json', 'details', 'help', 'version', 'github', 'markdown'].includes(key))
      input[camel(key)] = true;
  for (const key of Object.keys(limitKeys) as (keyof typeof limitKeys)[])
    if (f[limitFlag(key)] !== undefined) input[key] = f[limitFlag(key)];
  if (f.sizes !== undefined) {
    const parts = list(f.sizes);
    if (!parts.every((x) => /^\d+$/.test(x) && Number(x) > 0))
      throw new Error('Use positive whole numbers for --sizes, e.g. 2000,4000,8000.');
    input.sizes = parts.map(Number);
  }
  for (const key of ['runs', 'steps', 'timeout']) {
    if (f[key] === undefined) continue;
    if (!/^\d+$/.test(String(f[key])))
      throw new Error('--' + key + ' must be ' + (accepts(key) ?? 'a whole number') + '.');
    input[key] = Number(f[key]);
  }
  if (f.rounds !== undefined) {
    const { minRounds, maxRounds } = noiseLimits;
    const n = /^\d+$/.test(String(f.rounds)) ? Number(f.rounds) : 0;
    if (n < minRounds || n > maxRounds)
      throw new Error('--rounds must be a whole number from ' + minRounds + ' to ' + maxRounds + '.');
    delete input.rounds;
    input.noiseRounds = n;
  }
  for (const [flag, key] of [
    ['max-slowdown', 'slowdown'],
    ['max-growth', 'growth'],
    ['gain', 'gain'],
  ] as const) {
    if (f[flag] === undefined) continue;
    const fraction = fractionFromPercent(String(f[flag]));
    if (fraction === undefined) throw new Error('--' + flag + ' must be ' + accepts(flag) + '.');
    delete input[camel(flag)];
    input[key] = fraction;
  }
  if (f.budget !== undefined) {
    const duration = /^(\d+)([smh]?)$/.exec(String(f.budget));
    const seconds = duration
      ? Number(duration[1]) * (duration[2] === 'h' ? 3600 : duration[2] === 'm' ? 60 : 1)
      : NaN;
    if (!(seconds >= 1 && seconds <= 86400)) throw new Error('--budget must be ' + accepts('budget') + '.');
    input.budget = seconds;
  }
  for (const key of ['test', 'build', 'profile-command'])
    if (f[key] !== undefined) input[camel(key)] = commandList(key, f[key]);
  if (argv) input.argv = argv;

  // A command alone is the question this tool is for.
  const name = typed ?? (Object.keys(input).length ? 'find' : undefined);
  if (f.config !== undefined && name !== 'mcp') throw new Error('Use --config with fast mcp only.');
  if (name === 'mcp') {
    if (rest.length || Object.keys(input).length || json || details)
      throw new Error('fast mcp takes --cwd and --config only.');
    return { name, root, input: {}, config: f.config };
  }
  if (name && !(commands as readonly string[]).includes(name))
    throw new Error(formerCommand(name) ?? 'Unknown command ' + name + '.');
  if (name) words(name, rest, input);
  // --plan alone means the usual file.
  if (input.plan === true) delete input.plan;
  if (f.plan) input.plan ??= 'fast-checks.json';
  return { name, root, input: input as Options };
}

async function invoke(root: string, cmd: Command, o: Options, guided = false): Promise<View> {
  const indicator = json ? undefined : spinner(activity(cmd, o));
  const control = new AbortController();
  const cancel = () => {
    if (!control.signal.aborted) indicator?.update('Stopping and cleaning up');
    control.abort(new Error('Operation cancelled.'));
  };
  process.on('SIGINT', cancel);
  process.once('SIGTERM', cancel);
  process.once('SIGHUP', cancel);
  let release: (() => void) | undefined;
  try {
    if (guided && process.stdin.isTTY) release = (await import('./menu.js')).watchStop(cancel);
    const { Engine } = await import('./engine.js');
    const e = new Engine(root, indicator?.update, control.signal, inventory(cmd));
    const done = await e.execute(cmd, o);
    const latest = json || !done.session ? undefined : e.vault.list()[0];
    const view = forProject(done, e.vault.root, json, latest);
    indicator?.stop();
    if (json) console.log(JSON.stringify({ ...answer(view), ...(details ? { scan: view.scan } : {}) }));
    else {
      if (view.service)
        view.message = (await import('./service/index.js')).renderService(view.service, details);
      if (view.regression)
        view.message = (await import('./regression/index.js')).renderRegression(view.regression, details);
      const { render } = await import('./ui.js');
      console.log(render({ ...view, root: e.vault.root }, details, guided));
    }
    if (!guided) process.exitCode = exitCode(view);
    return view;
  } catch (e) {
    indicator?.stop();
    throw e;
  } finally {
    release?.();
    process.off('SIGINT', cancel);
    process.off('SIGTERM', cancel);
    process.off('SIGHUP', cancel);
  }
}
async function main() {
  const p = parse();
  if (!p) return;
  if (p.name === 'pr') {
    const { runPR } = await import('./pr/command.js');
    process.exitCode = await runPR(args);
    return;
  }
  if (p.name === 'mcp') {
    if ('config' in p && p.config !== undefined) {
      const { connection } = await import('./connection.js');
      console.log(connection(p.root, String(p.config)));
      return;
    }
    const { serve } = await import('./mcp.js');
    await serve(p.root);
    return;
  }
  if (p.name) {
    await invoke(p.root, p.name as Command, p.input);
    return;
  }
  if (!process.stdin.isTTY || !process.stdout.isTTY || json) {
    console.log(json ? JSON.stringify(helpData()) : help());
    return;
  }
  const { Engine } = await import('./engine.js');
  const engine = new Engine(p.root);
  const { withKeyboard, MenuInterrupt } = await import('./menu.js');
  const { consoleUI } = await import('./console.js');
  try {
    await withKeyboard(() => consoleUI(engine, (e, name, o) => invoke(e.vault.root, name, o, true)));
  } catch (error) {
    if (!(error instanceof MenuInterrupt)) throw error;
    process.exitCode = 130;
  }
}
main().catch(async (e) => {
  const failure = problem(e, named);
  if (json)
    console.log(
      JSON.stringify({
        schema: 2,
        outcome: 'error',
        error: { message: failure.error, code: failure.code, hint: failure.hint },
      }),
    );
  else {
    const { coral, muted, plain } = await import('./terminal.js');
    const text =
      '\n  ' +
      coral('×') +
      ' ' +
      failure.error.replaceAll('\n', '\n    ') +
      (failure.hint ? '\n    ' + muted(failure.hint) : '') +
      '\n';
    console.error(process.stderr.isTTY ? text : text.split('\n').map(plain).join('\n'));
  }
  process.exitCode = failure.code === 'cancelled' ? 130 : 1;
});
