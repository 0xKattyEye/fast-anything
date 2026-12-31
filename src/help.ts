import { printArg } from './commands.js';
import { limitFlags } from './limits.js';
import { commands, version } from './meta.js';
import type { Command } from './model.js';
import { formerCommand } from './problems.js';
import { bold, columns, coral, ivory, logo, muted, plain, width, wrap } from './terminal.js';

type Topic = Command | 'mcp' | 'pr';
type Guide = {
  /** One line for the list of commands. */
  title: string;
  about?: string[];
  usage: string[];
  options?: string[];
  examples?: string[];
};
const workload = ['script', 'workspace', 'workload', 'no-infer'];
const topics: Record<Topic, Guide> = {
  find: {
    title: 'Run a command in a private copy and list everything that makes it slow',
    about: [
      'Slow computing, waits, locks, repeated reads and queries, slow start-up, memory and disk, with the most expensive first. Your files are never changed.',
    ],
    usage: ['find -- COMMAND ...', 'find --script NAME', 'find --scenario FILE'],
    options: [
      ...workload,
      'test',
      'build',
      'scenario',
      'resources',
      'runs',
      'memory',
      'quick',
      'whole',
      'sizes',
      'leaks',
      'focus',
      'inputs',
      'resident',
      'timeout',
      'profile-command',
    ],
    examples: [
      'find -- python main.py',
      'find --script bench',
      'find --resources -- node bench.mjs',
      'find --sizes 1000,2000,4000 -- node bench.mjs {n}',
      'find --leaks --focus app.py::handle --inputs cases.json',
    ],
  },
  explain: {
    title: 'Explain one problem: line, cause, who calls it, time lost and how sure it is',
    usage: ['explain [NUMBER | PATH::FUNCTION]'],
    options: ['session'],
    examples: ['explain', 'explain 2', 'explain src/store.py::load'],
  },
  compare: {
    title: 'See what got slower between two runs or two versions, and find the commit',
    about: [
      'Without options it compares the last two runs of find for the same command. With --base it runs both versions now.',
    ],
    usage: [
      'compare [BEFORE AFTER]',
      'compare --base REVISION [-- COMMAND ...]',
      'compare --find-commit --base REVISION',
    ],
    options: [
      'force',
      'base',
      'head',
      'find-commit',
      'steps',
      'goal',
      'max-slowdown',
      'max-growth',
      ...workload,
      'test',
      'build',
      'scenario',
      'runs',
      'timeout',
    ],
    examples: [
      'compare',
      'compare --base main -- python main.py',
      'compare --find-commit --base v1.2.0 -- node bench.mjs',
    ],
  },
  check: {
    title: 'After your edit: is it faster, and is the result still right?',
    about: [
      'Compares your files as they are now with the version that find measured. The answer is faster, not faster or "I cannot tell".',
    ],
    usage: [
      'check',
      'check --max-memory 512MiB -- COMMAND ...',
      'check --plan [FILE]',
      'check --noise -- COMMAND ...',
    ],
    options: [
      'session',
      'goal',
      'gain',
      'max-slowdown',
      'runs',
      'budget',
      ...limitFlags,
      'plan',
      'only',
      'dry-run',
      'plan-hash',
      'noise',
      'rounds',
      ...workload,
      'scenario',
    ],
    examples: [
      'check',
      'check --goal memory',
      'check --plan --dry-run',
      'check --max-time 2s --max-memory 512MiB -- python main.py',
    ],
  },
  report: {
    title: 'Write a page with the results, to read offline or to share',
    usage: ['report', 'report --all'],
    options: ['session', 'all', 'profile'],
    examples: ['report', 'report --profile speedscope'],
  },
  history: { title: 'List the saved runs of this project', usage: ['history'] },
  init: {
    title: 'Save the command to measure in fast.toml',
    usage: ['init -- COMMAND ...', 'init --script NAME'],
    options: [...workload, 'test', 'build'],
    examples: ['init -- python main.py'],
  },
  languages: {
    title: 'Show what find can say for each language',
    usage: ['languages [NAME]'],
    examples: ['languages', 'languages go'],
  },
  doctor: { title: 'Check that everything needed is installed', usage: ['doctor'] },
  mcp: {
    title: 'Connect an AI agent: the same four commands as tools',
    usage: ['mcp --config json', 'mcp'],
    options: ['config'],
    examples: ['mcp --config json'],
  },
  pr: {
    title: 'Measure a pull request with the rules in .github/fast-anything.json',
    usage: ['pr --base REVISION --head REVISION', 'pr --github'],
    options: ['base', 'head', 'github', 'dry-run', 'markdown'],
    examples: ['pr --base main --head HEAD --dry-run'],
  },
};

const text: Record<string, [string, string]> = {
  session: ['ID', 'Use this saved run (default: the latest)'],
  script: ['NAME', 'Run a script of package.json'],
  workspace: ['PATH', 'The package or folder that holds the script'],
  workload: ['NAME', 'Run a command saved in fast.toml'],
  'no-infer': ['', 'Do not look for a build, type check or test'],
  test: ['JSON', 'Test command, e.g. \'["npm","test"]\''],
  build: ['JSON', 'Build command to run first, in the same form'],
  scenario: ['FILE', 'Measure a local HTTP service, usually fast-service.json'],
  resources: ['', 'Also measure memory, CPU, disk and GPU over several runs'],
  memory: ['', 'Also find the functions that allocate the most memory'],
  quick: ['', 'Skip counting calls (Python, JavaScript, TypeScript)'],
  whole: ['', 'Time the whole command only'],
  sizes: ['N,N,N', 'Repeat with growing input. Write {n} in the command'],
  leaks: ['', 'Repeat the same work and check whether memory keeps growing'],
  focus: ['PATH::NAME', 'With --leaks: the function to repeat'],
  inputs: ['FILE', 'With --leaks: JSON file with lists of arguments'],
  resident: ['', 'With --leaks and --scenario: memory of the server process'],
  timeout: ['SECONDS', 'Most time for one run'],
  'profile-command': ['JSON', 'Use your own profiler'],
  force: ['', 'Compare two different commands anyway'],
  base: ['REVISION', 'The earlier version'],
  head: ['REVISION', 'The later version (default: your files now)'],
  'find-commit': ['', 'Search the history between base and now'],
  steps: ['N', 'Most versions to measure in the search'],
  goal: ['WHAT', 'speed, memory, cpu, gpu or vram (default: speed)'],
  gain: ['PERCENT', 'Smallest gain that counts'],
  'max-slowdown': ['PERCENT', 'Allowed slowdown'],
  'max-growth': ['PERCENT', 'Allowed growth of the resource in --goal'],
  runs: ['N', 'Runs to time, from 3 to 100'],
  budget: ['TIME', 'Stop after this long, such as 90s or 10m'],
  plan: ['[FILE]', 'Run the checks listed in fast-checks.json'],
  only: ['ID', 'With --plan: one of them'],
  'dry-run': ['', 'Show what would run, and run nothing'],
  'plan-hash': ['SHA256', 'With --plan: refuse to run if the file changed'],
  noise: ['', 'Measure how small a change can be seen on this computer'],
  rounds: ['N', 'With --noise: how many rounds'],
  all: ['', 'One page with every saved run'],
  profile: ['FORMAT', 'Also export the stacks: folded or speedscope'],
  config: ['json|toml', 'Print the settings to paste in your agent'],
  github: ['', 'Read the pull request from GitHub Actions'],
  markdown: ['', 'Write the result as Markdown'],
  'max-time': ['TIME', 'Limit for every run, such as 500ms or 2s'],
  'max-memory': ['SIZE', 'Peak memory limit, such as 512MiB'],
  'max-cpu': ['TIME', 'CPU time limit'],
  'max-gpu': ['TIME', 'GPU time limit'],
  'max-vram': ['SIZE', 'Video memory limit'],
  'max-read': ['SIZE', 'Limit on bytes read'],
  'max-write': ['SIZE', 'Limit on bytes written'],
};
const everywhere: [string, string, string][] = [
  ['cwd', 'PATH', 'The project folder (default: this one)'],
  ['details', '', 'Show everything that was measured'],
  ['json', '', 'Print the answer as JSON'],
];

// PowerShell takes a bare -- away, so examples show it quoted there.
const shell = (line: string) => line.replace(/ -- /g, ' ' + printArg('--') + ' ');
function rows(items: [string, string][], w: number) {
  const column = Math.min(30, Math.max(...items.map(([name]) => columns(name))) + 3);
  return items.flatMap(([name, about]) =>
    w < 60
      ? ['  ' + ivory(name), ...wrap(about, w - 6).map((part) => '    ' + muted(part))]
      : wrap(about, w - column - 4).map(
          (part, i) => '  ' + ivory((i ? '' : name).padEnd(column)) + muted(part),
        ),
  );
}
const isTopic = (name: string): name is Topic => Object.hasOwn(topics, name);
function known(name?: string): Topic | undefined {
  if (!name) return;
  if (isTopic(name)) return name;
  throw new Error(formerCommand(name) ?? 'Unknown command ' + name + '.');
}

export function help(name?: string) {
  const w = width();
  const topic = known(name);
  if (topic) {
    const g = topics[topic];
    return [
      '',
      '  ' + bold('fast ' + topic),
      ...wrap(g.title + '.', w - 4).map((part) => '  ' + part),
      ...(g.about ?? []).flatMap((line) => ['', ...wrap(line, w - 4).map((part) => '  ' + muted(part))]),
      '',
      ...g.usage.map((line) => '  ' + coral(plain('fast ' + shell(line)))),
      ...(g.options?.length
        ? [
            '',
            '  ' + bold('Options'),
            ...rows(
              g.options.map((key) => [
                '--' + key + (text[key]![0] ? ' ' + text[key]![0] : ''),
                text[key]![1],
              ]),
              w,
            ),
          ]
        : []),
      '',
      '  ' + bold('Everywhere'),
      ...rows(
        everywhere.map(([key, value, about]) => ['--' + key + (value ? ' ' + value : ''), about]),
        w,
      ),
      ...(g.examples
        ? ['', '  ' + bold('Examples'), ...g.examples.map((line) => '  ' + plain('fast ' + shell(line)))]
        : []),
      '',
    ].join('\n');
  }
  const list = (names: readonly Topic[]) =>
    rows(
      names.map((key) => [key, topics[key].title]),
      w,
    );
  return [
    logo('Find what is slow, and know when it is fixed').trimEnd(),
    '',
    ...list(['find', 'explain', 'compare', 'check']),
    '',
    '  ' + bold('Also'),
    ...list(['report', 'history', 'init', 'languages', 'doctor', 'mcp', 'pr']),
    '',
    '  ' + bold('Start here'),
    '  ' + plain('fast ' + shell('find -- python main.py')),
    '',
    ...wrap(
      'You or your agent edit the code. Fast Anything measures it in private copies and never changes your files.',
      w - 4,
    ).map((part) => '  ' + muted(part)),
    '  ' + muted('fast COMMAND --help shows the options. fast alone opens the menu.'),
    '',
  ].join('\n');
}

export function helpData(name?: string) {
  const topic = known(name);
  const one = (key: Topic) => ({
    command: key,
    title: topics[key].title,
    usage: topics[key].usage.map((line) => 'fast ' + line),
    options: Object.fromEntries((topics[key].options ?? []).map((flag) => ['--' + flag, text[flag]![1]])),
  });
  return topic
    ? { version, ...one(topic) }
    : { version, commands: [...commands, 'mcp' as const, 'pr' as const].map(one) };
}
