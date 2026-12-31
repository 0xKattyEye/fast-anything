import { printArg } from './commands.js';
import { errorText } from './system.js';

const hints = {
  rebuild_required:
    'Set build under [checks] in fast.toml, start the program that build writes, and run fast find again.',
  build_failed:
    'Run the build in the project folder and correct it. If the command is wrong, change build under [checks] in fast.toml.',
  nothing_changed: '',
};

export class ProblemError extends Error {
  constructor(
    readonly code: keyof typeof hints,
    message: string,
    readonly hint?: string,
  ) {
    super(message);
  }
}

/** Commands of earlier versions, and what does the same now. */
const renamed: Record<string, string> = {
  scan: 'find',
  inspect: 'find',
  resources: 'find --resources',
  leaks: 'find --leaks',
  scale: 'find --sizes',
  service: 'find --scenario',
  noise: 'check --noise',
  verify: 'check',
  context: 'explain',
  status: 'explain',
  guard: 'compare --base',
  investigate: 'compare --find-commit',
  studio: 'report --all',
};
const removed = new Set(['optimize', 'go', 'plan', 'prepare', 'apply', 'undo', 'diff', 'size']);

/** What to say about a command that is not there, or undefined when it never was. */
export function formerCommand(name: string) {
  if (Object.hasOwn(renamed, name)) return 'fast ' + name + ' is now fast ' + renamed[name] + '.';
  if (name === 'demo')
    return 'fast demo was removed in 4.5.1. Run fast find in one of the folders under examples.';
  if (removed.has(name))
    return (
      'fast ' +
      name +
      ' was removed in 4.5.1. Fast Anything no longer edits code: fast find shows what is slow, you or your agent edit it, and fast check tells whether it worked.'
    );
}

// What a command-line option takes, in plain words, by its name in the option schema. A test keeps the
// numbers in step with that schema.
const takes: Record<string, string> = {
  budget: 'a duration from 1 second to 24 hours, such as 90s, 5m or 1h',
  runs: 'a whole number from 3 to 100',
  gain: 'a percentage from 0 to under 100, such as 5',
  noiseRounds: 'a whole number from 8 to 40',
  steps: 'a whole number from 1 to 32',
  sizes: '3 to 8 whole numbers joined with commas, such as 2000,4000,8000',
  timeout: 'a whole number of seconds from 1 to 3600',
  slowdown: 'a percentage such as 5',
  growth: 'a percentage such as 5',
  session: 'a session ID as history lists it',
  before: 'a session ID as history lists it, or several joined with commas',
  after: 'a session ID as history lists it, or several joined with commas',
};
// Options that are typed without a name: compare BEFORE AFTER.
const positional: Record<string, string> = { before: 'BEFORE', after: 'AFTER' };
// An option's name on the command line, when it is not its schema name in kebab case.
const flagNames: Record<string, string> = {
  noiseRounds: 'rounds',
  slowdown: 'max-slowdown',
  growth: 'max-growth',
};
const schemaNames = Object.fromEntries(Object.entries(flagNames).map(([key, flag]) => [flag, key]));

export const flagOf = (key: string) =>
  flagNames[key] ?? key.replace(/[A-Z]/g, (letter) => '-' + letter.toLowerCase());

/** Why one command refuses an option that the command line accepts for others. */
export const notFor = (command: string, key: string) =>
  key === 'argv'
    ? command + ' does not take a command after --.'
    : command + ' does not take --' + flagOf(key) + '.';

/** What `--flag` accepts, or undefined when no plain wording is kept for it. */
export const accepts = (flag: string) => takes[schemaNames[flag] ?? flag];

const either = (values: unknown[]) =>
  values.length > 1 ? values.slice(0, -1).join(', ') + ' or ' + values.at(-1) : String(values[0]);
// One sentence for one refused option, with the option as it is typed and never a path into the
// option schema: `--sizes.2` or `--profile: Invalid option` say nothing to the person who typed it.
function optionProblem(i: { path: PropertyKey[]; message: string; code?: string; values?: unknown }) {
  if (!i.path.length) return i.message;
  const key = String(i.path[0]);
  // A rule written for this option already names it and says what to type.
  if (i.message.includes('--' + flagOf(key))) return i.message;
  const flag = positional[key] ?? '--' + flagOf(key);
  if (takes[key]) return flag + ' must be ' + takes[key] + '.';
  // One of a few words.
  if (i.code === 'invalid_value' && Array.isArray(i.values) && i.values.length)
    return flag + ' must be ' + either(i.values) + '.';
  return flag + ': ' + i.message;
}

/** The line that says where to read more. Names the command the person typed when it has its own help. */
export const helpFor = (command?: string) =>
  command
    ? 'Run fast ' + command + ' --help for the options and examples.'
    : 'Run fast --help to list the commands.';

// A failed command can end in one very long line, and a long argument is repeated in the failure. Neither
// may fill a terminal or the context of the agent that asked. The start and the end say the most.
const longest = 4000;
export const bounded = (text: string) =>
  text.length <= longest
    ? text
    : text.slice(0, 1200) + ' … [' + (text.length - 3600) + ' characters left out] … ' + text.slice(-2400);

/**
 * A message and a hint for a failure. `command` is the command line's own command, when it has one, so the
 * hint points at that command's help and never at another's. An agent that called a tool cannot read the
 * command line's help, so `agent` points it at the tool's own input schema.
 */
export function problem(error: unknown, command?: string, agent = false) {
  if (error instanceof ProblemError) {
    const hint = error.hint ?? hints[error.code];
    return {
      schema: 1,
      code: error.code,
      error: bounded(errorText(error)),
      hint: (agent ? forAgent(hint) : hint) || undefined,
    };
  }
  const e = error as Refused;
  const said = bounded(raw(e, error));
  // The worker starts its sentences in lower case. A command's own name keeps its spelling.
  const message = said
    .replace(/^baseline build failed\.\s*/, 'The build failed: ')
    .replace(/^baseline failed\.\s*/, 'The command failed: ')
    .replace(/^(?:the|cannot|expected|could|no) /, (word) => word[0]!.toUpperCase() + word.slice(1));
  // A refused option is wrong input whatever its sentence says, also one typed without a name.
  const match =
    hinted(said, command, agent) ??
    (e?.issues?.length ? ([/./, 'invalid_input', inputHint(command, agent)] as const) : undefined);
  const words = (text: string) => (agent ? forAgent(text) : text);
  return {
    schema: 1,
    code: match?.[1] ?? 'operation_failed',
    // What a program printed stays as it is. Only this tool's own sentences name its commands and options.
    error: /^The command failed|\n/.test(message) ? message : words(message),
    // A message that already says what to do has an empty hint in its rule.
    hint: match?.[2] ? words(match[2]) : undefined,
  };
}
const tools = new Set(['find', 'explain', 'compare', 'check']);
/** Say a sentence written for the command line in the words an agent can use: tools and their fields. */
export function forAgent(text: string) {
  return text
    .replace(/\bfast ([a-z]+)\b/g, (all, name: string) => (tools.has(name) ? 'fast_' + name : all))
    .replace(/(^|[\s(,])--([a-z][a-z-]*)/g, (_, before: string, flag: string) => before + fieldOf(flag))
    .replace(/a command after --(?=[.,]|$)/g, 'argv');
}
const fieldOf = (flag: string) =>
  schemaNames[flag] ?? flag.replace(/-([a-z])/g, (_, letter: string) => letter.toUpperCase());
type Refused = { issues?: { path: PropertyKey[]; message: string; code?: string; values?: unknown }[] };
const inputHint = (command: string | undefined, agent: boolean) =>
  agent ? "Check this tool's input schema for the fields and values it accepts." : helpFor(command);
function raw(e: Refused, error: unknown) {
  return e?.issues?.length
    ? // One sentence an option, however many of its values are wrong: `--sizes 0,-1` is one mistake.
      [...new Set(e.issues.map(optionProblem))].join('\n')
    : errorText(error);
}
function hinted(message: string, command: string | undefined, agent: boolean) {
  // Windows stops cmd.exe from searching the current folder when this variable exists, with any value.
  const hidesCurrentFolder =
    process.platform === 'win32' && process.env.NoDefaultCurrentDirectoryInExePath !== undefined;
  const example = 'fast find ' + printArg('--') + ' node bench.mjs';
  const rules: [RegExp, string, string][] = [
    [
      /^(?:baseline |target |unstable or unavailable original: without the edit, )?build failed\./i,
      'build_failed',
      hints.build_failed,
    ],
    [
      /print a deterministic result|declare output files or state/i,
      'missing_output',
      'Make the command print a stable result, such as a total or a checksum, or name its output files in fast.toml.',
    ],
    [
      /^Check plan changed after review/i,
      'check_plan_changed',
      'Read it again with fast check --plan --dry-run.',
    ],
    [
      /^(?:Check plan not found|Invalid check |Duplicate check ID|Unknown check ID|Use a regular check plan)/i,
      'check_plan_invalid',
      'Try it with fast check --plan --dry-run, which runs nothing.',
    ],
    [/cancell?ed|operation was aborted/i, 'cancelled', ''],
    [/^No session (?:yet\. Compare|to compare with)/i, 'session_missing', ''],
    [
      /^No session yet/i,
      'session_missing',
      agent
        ? 'Call fast_find first, with the command to measure in argv.'
        : 'Run fast find first, e.g. ' + example + '.',
    ],
    [
      /No session|session belongs|session.json/i,
      'session_missing',
      'fast history lists the saved sessions.',
    ],
    [/^Git does not know the revision/i, 'revision_missing', ''],
    [
      /^No project folder at/i,
      'invalid_input',
      agent
        ? 'The server was started with a folder that is not there. Start fast mcp again with --cwd set to the project.'
        : '',
    ],
    [
      /No command to measure|workspace package|No script|workload.*required|No workload|unknown workload/i,
      'workload_required',
      agent
        ? 'Call fast_find without arguments to list what can be measured, or pass argv such as ["node","bench.mjs"].'
        : 'fast find alone lists what it can measure. Or give a command, e.g. ' + example + '.',
    ],
    [/^Put -- before/i, 'invalid_input', ''],
    [
      /^No source files found/i,
      'no_source',
      'Run it from the project folder that holds the code the command runs.',
    ],
    [
      /\n.+ is in your project, but in a repository of its own, so the private copy does not have it\.$/,
      'file_ignored',
      'Run Fast Anything in that repository, or measure a command that does not need it.',
    ],
    [
      /exists in your project and was excluded (?:by (?:\.gitignore|Git ignore rules)|from isolated snapshots)/,
      'excluded_artifact',
      'Set build under [checks] in fast.toml, so the private copy can make it.',
    ],
    [
      /\n.+ is in your project, but Git ignores it, so the private copy does not have it\.$/,
      'file_ignored',
      'Create it in the command you measure, or track it in Git if it holds nothing private.',
    ],
    [
      /Cannot find (?:package|module)|ERR_MODULE_NOT_FOUND|Cannot resolve|ModuleNotFoundError/i,
      'dependency_missing',
      'Install the dependencies and run the command once in the project.',
    ],
    [/snapshot changed/i, 'snapshot_changed', 'Run fast find again.'],
    [/^No problem /i, 'focus_missing', ''],
    [
      /^cannot find the program /i,
      'program_missing',
      'Check the spelling and that the program is on PATH, or give its full path.',
    ],
    [
      /compiler|missing native worker|not found on PATH/i,
      'tool_missing',
      'fast doctor shows which tools are installed.',
    ],
    [/another.*running|busy|locked/i, 'busy', 'Wait for the running command to finish.'],
    ...(hidesCurrentFolder
      ? [
          [
            // cmd.exe answers with the name it could not find in quotes, in the language of Windows.
            /expected a successful command|baseline failed\.?\s*['"«]/i,
            'operation_failed',
            'This Windows has NoDefaultCurrentDirectoryInExePath set, so cmd.exe does not look in the current folder. If the command runs a script by name, write .\\name.cmd, not name.cmd.',
          ] as [RegExp, string, string],
        ]
      : []),
    [
      /not inside a Git repository/i,
      'git_required',
      'Run it from a folder that Git tracks, with the commits you want to compare.',
    ],
    [/^fast [a-z]+ (?:is now|was removed)/, 'command_moved', ''],
    [
      /unknown command|--|input|unknown option|unsupported option|takes at most|is on both sides|two different sessions/i,
      'invalid_input',
      inputHint(command, agent),
    ],
  ];
  // What the person's program printed is not about this tool: a -- in it is not one of our options.
  const printed = /^(?:the command|baseline) failed/i.test(message);
  return rules.find(
    ([re, code]) =>
      re.test(message) &&
      (!printed ||
        ['build_failed', 'file_ignored', 'dependency_missing', 'tool_missing', 'operation_failed'].includes(
          code,
        )),
  );
}
