import { z } from 'zod';
import { commands, idPattern } from './meta.js';
import type { planNames } from './meta.js';
import { noiseLimits } from './noise-report.js';
export { commands, version, symbolId } from './meta.js';
export type Command = (typeof commands)[number];
export const idSchema = z.string().regex(idPattern, 'Use an ID as history shows it.');
// One session ID, or up to 16 separated by commas: runs of one side that compare adds up.
const idList = z.string().regex(/^[a-z0-9-]{1,48}(,[a-z0-9-]{1,48}){0,15}$/);
export const runtimeGoal = z.enum(['speed', 'memory', 'cpu', 'gpu', 'vram']);
export type RuntimeGoal = z.infer<typeof runtimeGoal>;
const path = z
  .string()
  .min(1)
  .max(2048)
  .regex(/^[^\x00-\x1f\x7f]+$/);
const durationLimit = z.string().max(32).optional().describe('Limit for every run, in ms or s.');
const byteLimit = z.string().max(32).optional().describe('Limit for every run, e.g. 512MiB.');
export const capFields = {
  maxTime: durationLimit,
  maxMemory: byteLimit,
  maxCpu: durationLimit,
  maxGpu: durationLimit,
  maxVram: byteLimit,
  maxRead: byteLimit,
  maxWrite: byteLimit,
};
/** A file of project checks (fast-checks.json) and which of them to run. */
export const planFields = {
  plan: path.optional().describe('Project checks file, usually fast-checks.json.'),
  only: z
    .string()
    .regex(/^[A-Za-z0-9][A-Za-z0-9._-]{0,79}$/)
    .optional()
    .describe('Run just this check of the file.'),
  dryRun: z.boolean().optional().describe('Validate the file without running anything.'),
  planHash: z
    .string()
    .regex(/^[a-f0-9]{64}$/)
    .optional()
    .describe('SHA-256 of the reviewed file.'),
} satisfies Record<(typeof planNames)[number], z.ZodType>;
export const options = z.strictObject({
  ...capFields,
  ...planFields,
  session: idSchema.optional().describe('Session ID (default: the latest find).'),
  before: idList.optional().describe('Earlier session ID. Commas add up several runs.'),
  after: idList.optional().describe('Later session ID. Commas add up several runs.'),
  force: z.boolean().optional().describe('Compare sessions that measured different commands.'),
  // What to measure: one of these.
  argv: z.array(z.string()).optional().describe('Command without a shell, e.g. ["node","bench.mjs"].'),
  workload: z.string().min(1).optional().describe('Name in fast.toml.'),
  script: z.string().min(1).optional().describe('Name in package.json.'),
  scenario: z.string().min(1).optional().describe('Local HTTP scenario, usually fast-service.json.'),
  workspace: z.string().min(1).optional().describe('Package or folder that holds the script.'),
  noInfer: z.boolean().optional().describe('Skip the builds, type checks and tests found by themselves.'),
  test: z.array(z.string()).optional().describe('Test command, as argv.'),
  build: z.array(z.string()).optional().describe('Build command, as argv.'),
  // How to find.
  quick: z.boolean().optional().describe('Python, JavaScript and TypeScript: skip counting calls.'),
  whole: z.boolean().optional().describe('Time the whole command only, without functions.'),
  memory: z.boolean().optional().describe('Also attribute memory allocations to functions.'),
  resources: z.boolean().optional().describe('Measure memory, CPU, disk and GPU over several runs.'),
  sizes: z
    .array(
      z
        .number()
        .int('Use positive whole numbers for --sizes, e.g. 2000,4000,8000.')
        .min(1, 'Use positive whole numbers for --sizes, e.g. 2000,4000,8000.'),
    )
    .min(3, 'Give at least 3 different sizes with --sizes, e.g. 2000,4000,8000.')
    .max(8, 'Give at most 8 sizes with --sizes.')
    .optional()
    .describe('3 to 8 input sizes. Write {n} in the command. Shows what grows fastest.'),
  leaks: z.boolean().optional().describe('Repeat the same work and check whether memory keeps growing.'),
  resident: z.boolean().optional().describe('With leaks and a scenario: the memory of the server process.'),
  inputs: path.optional().describe('With leaks: JSON file with 1 to 16 lists of arguments.'),
  profileCommand: z.array(z.string()).min(1).optional().describe('Own profiler command, as argv.'),
  focus: z.string().min(1).optional().describe('path::function, or the number of a problem.'),
  // How to compare and check.
  base: z.string().min(1).optional().describe('Git revision to compare with.'),
  head: z.string().min(1).optional().describe('Later Git revision. Default: the files as they are now.'),
  findCommit: z.boolean().optional().describe('Search the Git history for the commit that slowed it.'),
  steps: z.number().int().min(1).max(32).optional().describe('Most revisions to measure.'),
  goal: runtimeGoal.optional().describe('What has to improve. Default: speed.'),
  gain: z.number().min(0).lt(1).optional().describe('Smallest gain that counts (0.05 = 5%).'),
  slowdown: z.number().finite().min(0).optional().describe('Allowed slowdown (0.05 = 5%).'),
  growth: z.number().finite().min(0).optional().describe('Allowed growth of the goal (0.05 = 5%).'),
  runs: z.number().int().min(3).max(100).optional().describe('Exact timed runs per side.'),
  budget: z.number().int().min(1).max(86400).optional().describe('Most seconds to spend.'),
  timeout: z.number().int().min(1).max(3600).optional().describe('Most seconds for one run.'),
  noise: z.boolean().optional().describe('Measure how small a change can be seen on this machine.'),
  noiseRounds: z.number().int().min(noiseLimits.minRounds).max(noiseLimits.maxRounds).optional(),
  // Reports and setup.
  profile: z.enum(['folded', 'speedscope']).optional().describe('Also export the recorded stacks.'),
  all: z.boolean().optional().describe('One page with every saved run of the project.'),
  language: z.string().trim().min(1).max(256).optional(),
});
export type Options = z.infer<typeof options>;
export type SymbolRef = { file: string; name: string; line: number };
export type Hot = {
  sampled?: boolean;
  runtime?: SymbolRef;
  mapping?: 'sourcemap' | 'tsconfig';
  symbol: SymbolRef;
  self: number;
  total: number;
  // Seconds in the function and in what it called outside the project (built-ins, the runtime,
  // libraries), up to the next project function. Absent for languages whose profiler reports own time only.
  charged?: number;
  share: number;
  // The lines most of the function's time goes to, heaviest first, with the part of the run spent
  // there or in the call made there. Absent where the profiler cannot tell lines apart.
  lines?: [line: number, share: number][];
  calls: number | null;
  distinct: number | null;
  // Fingerprinted calls before a census limit.
  inputPrefix?: { calls: number; distinct: number };
  pure: boolean;
  known: boolean;
  // The programs the function waited for, without their arguments.
  waits?: { command: string; seconds: number; count: number; profiled?: boolean }[];
};
export type Link = { symbol: SymbolRef; seconds: number };
export type Facts = {
  endLine: number;
  parameters: string[];
  async: boolean;
  generator: boolean;
  effects: string[];
  patterns: { kind: string; line: number }[];
  imports: { module: string; file: string | null }[];
  sites: { name: string; target: string | null; line: number; loopDepth: number; awaited: boolean }[];
  callers: Link[];
  callees: Link[];
  io: {
    kind: string;
    line: number | null;
    count: number;
    seconds: number;
    distinct: number | null;
    command?: string;
  }[];
  allocation: { bytes: number; count: number } | null;
};
/** A line of a function, the part of the run spent there or in the call it makes, and its text. */
export type HotLine = {
  line: number;
  share: number;
  call?: string;
  calls?: string[];
  loopDepth?: number;
  code?: string;
};
/** What the measurements say about one function. */
export type Opportunity = {
  lines?: HotLine[];
  operation?: {
    profileShare: number;
    callee: SymbolRef;
    calleeShare: number;
    site?: { line: number; loopDepth: number };
    experiment: string;
    validation: string;
  };
  focus: SymbolRef;
  kind: string;
  share: number;
  selfShare: number;
  evidence: string;
  suggestion: string;
  caution: string;
};
export type Issue = {
  blockers?: string[];
  locations?: { file: string; line: number; end_line: number; note: string }[];
  id: string;
  kind: string;
  title: string;
  targets: SymbolRef[];
  share: number;
  strategies: string[];
  portable: boolean;
  evidence: { label: string; value: string }[];
  risk: string;
  /** Whether the cause was counted in the run or read from the code. */
  certainty?: 'measured' | 'inferred';
};
/** What the clean run used, next to its time. */
export type Usage = {
  peakBytes?: number;
  cpuSeconds?: number;
  readBytes?: number;
  writeBytes?: number;
};
export type Scan = {
  usage?: Usage;
  childProcesses?: {
    command: string;
    seconds: number;
    count: number;
    profiled: boolean;
    durationBasis?: 'process';
    site?: SymbolRef;
    line?: number;
    cpuSeconds?: number;
    cpuCount?: number;
    image?: string;
    nativeSamples?: number;
    nativeFunctions?: { name: string; file?: string; line?: number; samples: number }[];
  }[];
  index?: {
    parsed: number;
    reused: number;
    removed: number;
    seconds: number;
    cache: 'cold' | 'warm' | 'rebuilt' | 'unavailable';
  };
  phases?: { snapshotMs: number; workerMs: number; analysisMs: number };
  quick?: boolean;
  stdoutPolicy?: { mode: 'ignore' } | { mode: 'filtered'; patterns: number };
  stdoutChecks?: Partial<Record<'baseline' | 'profile' | 'census', boolean>>;
  checks?: string[];
  links?: Record<string, Facts>;
  // Sampled import lines in the private tree. Inclusive shares may overlap.
  importSites?: { file: string; line: number; module: string; inclusiveShare: number }[];
  // Counts belong to each callee's first calls, not to one caller or the whole run.
  repeatedInputs?: {
    file: string;
    sites: {
      caller: string;
      line: number;
      callee: string;
      selfShare: number;
      firstCalls: number;
      estimatedDistinct: number;
    }[];
  };
  built?: boolean;
  level: 'replay' | 'profile' | 'workload';
  profileArgv?: string[];
  cargoTarget?: { package?: string; manifest?: string; buildHash?: string };
  functions?: unknown[];
  files: number;
  symbols: number;
  languages: string[];
  seconds: number;
  // Time for the separate baseline build. Never part of the measured program.
  buildSeconds?: number;
  // Untimed warmups per checkout for the selected workload. Defaults to zero.
  warmup?: number;
  // Wall time behind self and charged shares. The clean run has its own time in seconds.
  profileSeconds?: number;
  // Seconds between two samples of the profile, as the profiler measured it. Absent when unknown.
  interval?: number;
  // The command starts a program that no build command of the project makes.
  prebuilt?: boolean;
  command: string;
  workload: string;
  probes: number;
  notes: string[];
  issues: Issue[];
  // Where all of the run went, as shares of it. Absent for profilers that only list functions.
  account?: { kind: string; share: number }[];
  /** Installed code the run spends its time in, and the project functions that ask for it. */
  libraries?: { name: string; share: number; callers: { symbol: SymbolRef; share: number }[] }[];
  hot: Hot[];
  flame: [string[], number][];
  tests: boolean;
  runs: number;
  gain: number;
};
/** One thing that costs time, as `find` lists it and `explain` opens it. */
export type Finding = {
  /** Its place in the list, 1 for the most expensive. */
  number: number;
  kind: string;
  type:
    | 'compute'
    | 'wait'
    | 'lock'
    | 'repeat'
    | 'startup'
    | 'memory'
    | 'disk'
    | 'process'
    | 'library'
    | 'runtime';
  /** The kind in words: "N+1 requests". */
  label: string;
  title: string;
  where?: { file: string; function?: string; line?: number };
  share: number;
  seconds: number;
  /** The most the whole run could speed up if this cost nothing. */
  upTo?: number;
  /**
   * How sure the cause is. `measured`: counted during the run. `likely`: the time is measured and the
   * cause is read from the code. `unknown`: only the place is known.
   */
  certainty: 'measured' | 'likely' | 'unknown';
  lines?: HotLine[];
  places?: { file: string; line: number; note: string }[];
  evidence: string[];
  /** What to try, and what must stay the same. */
  try: string;
  keep: string;
};
export type PortQuestion = {
  function: string;
  file: string;
  share: number;
  from: string;
  question: string;
};
export type Findings = {
  summary: string;
  findings: Finding[];
  /** Findings left out of the list because each costs too little. */
  smaller: number;
  /** Where all of the run went, adding up to the whole. */
  account: { kind: string; title: string; share: number }[];
  port?: PortQuestion;
  notes: string[];
};
export type Explanation = {
  finding?: Finding;
  function?: {
    id: string;
    line: number;
    endLine?: number;
    self: number;
    total: number;
    calls: number | null;
    distinct: number | null;
    runtime?: string;
  };
  callers: { id: string; line: number; seconds: number }[];
  callees: { id: string; line: number; seconds: number }[];
  io: { kind: string; line: number | null; count: number; distinct: number | null; seconds: number }[];
  watch: string[];
  checks: string[];
  others: { number?: number; title: string; share: number }[];
};
export type Timing = {
  limits?: import('./limits.js').LimitReport;
  recheck?: import('./calibration.js').Recheck;
  goal?: RuntimeGoal | 'balanced';
  resources?: import('./measurements.js').Comparison;
  maxSlowdown?: number;
  before: number;
  after: number;
  speedup: number;
  noise: number;
  low: number;
  high: number;
  memoryRatio: number | null;
  minGain: number;
  // Runs per side at the first reading, when a close result was extended once.
  extendedFrom?: number;
  // Original runs within this many launches after a candidate were consistently slower.
  slowerAfterTrial?: 1 | 2;
  // Resource trials have a randomized schedule but no elapsed-time win count.
  schedule?: { order: 'drawn' | 'fixed'; orderSeed: string };
  // Rounds taken when an exact permutation test settled the verdict before all planned rounds.
  settled?: { after: number; planned: number; test: 'exact-permutation'; chance: number };
  // Rounds the candidate won against both runs of the original by more than the minimum gain, and
  // the chance of that many wins with no real gain. `proves` is true when the rounds, not the
  // interval, are what kept the change.
  // `order` is "drawn" when the order of the runs was drawn afresh for the session, which the proof
  // needs; `orderSeed` is the number it was drawn from.
  paired?: {
    rounds: number;
    wins: number;
    // When present, wins are counted at equal machine load. The samples stay unadjusted.
    load?: { slope: number; agrees: boolean; base: number[]; trial: number[]; control: number[] };
    chance: number;
    level: number;
    proves: boolean;
    order?: 'drawn' | 'fixed';
    orderSeed?: string;
    // The 95% interval of the speedup inside a round. It must be above 1 for the rounds to keep a change.
    low?: number;
    high?: number;
  };
  samples: { base: number[]; trial: number[]; control: number[] };
};
/** The worker's answer about one edit. `verdict` says it for people and agents. */
export type Result = {
  testCounts?: { runner: string; before: number; after: number | null };
  level?: 'replay' | 'workload';
  // Why the whole command was compared although single calls could have been.
  fallback?: string;
  status: 'keep' | 'rejected' | 'inconclusive';
  reason: string;
  timing?: Timing;
  replay?: ReplayCounts & { targets?: { source: string; runtime: string; counts: ReplayCounts }[] };
  checks?: string[];
  writes?: number;
  observed?: { stdout: 'ignored' | 'empty' | 'filtered' | 'exact'; files: number; state: number };
};
export type ReplayCounts = {
  capture?: {
    tests: 'passed' | 'failed' | 'omitted';
    targets: {
      target: string;
      callsSeen: number;
      visible: number;
      heldOut: number;
      fromTests: number;
      unusable: number;
    }[];
  };
  witnesses?: number;
  witnessMix?: { recorded: number; test: number; edge: number; fuzz: number; raised: number };
  mutations?: {
    id: string;
    kind: string;
    line: number;
    status: 'caught' | 'survived' | 'inconclusive';
    tried: number;
    origin?: 'recorded' | 'test' | 'edge' | 'fuzz';
    mismatch?: 'result' | 'exception' | 'mutation' | 'effects' | 'timeout' | 'crash';
  }[];
  recorded: number;
  heldOut: number;
  generated: number;
  skipped: number;
  caught: number;
  mutants: number;
};
export type Verdict = {
  /** Whether the goal (time unless another was asked for) improved. */
  speed: 'faster' | 'not-faster' | 'slower' | 'unknown';
  /** Whether the program still does the same. */
  result: 'same' | 'changed' | 'unknown';
  /** Faster, and the same result. */
  ok: boolean;
  headline: string;
  reason: string;
  next?: string;
  warnings: string[];
};
/** One `check` of the project's files against the copy that `find` measured. */
export type Attempt = {
  id: string;
  /** The changed files, and the functions changed in them where they can be told. */
  paths?: string[];
  functions?: string[];
  patch?: string;
  result?: Result;
  verdict?: Verdict;
  verifiedAt?: string;
  // Sessions of 4.5.0 and earlier name one function and how it was edited.
  focus?: SymbolRef;
};
export type Session = {
  engine?: string;
  execution?: import('./ts/project.js').Execution;
  modules?: string[];
  id: string;
  root: string;
  created: string;
  commit: string;
  tree: string;
  request: Options;
  scan: Scan;
  attempts: Attempt[];
};
export type Progress = (message: string) => void;
export type Outcome = 'found' | 'ready' | 'passed' | 'failed' | 'unclear' | 'needs-input' | 'ok';
export type Action = {
  command: Command;
  title: string;
  effect: 'read' | 'run' | 'write';
  tool?: string;
  args: Options;
  argv: string[];
};
export type View = {
  action: Command;
  root?: string;
  outcome?: Outcome;
  summary?: string;
  message?: string;
  session?: string;
  busy?: boolean;
  scan?: Scan;
  found?: Findings;
  explanation?: Explanation;
  check?: Attempt;
  resources?: import('./measurements.js').ResourceReport;
  scale?: import('./scale.js').ScaleReport;
  noise?: import('./noise-report.js').NoiseReport;
  leaks?: import('./leaks/index.js').LeakReport;
  service?: import('./service/index.js').ServiceReport;
  regression?: import('./regression/index.js').RegressionResult;
  compare?: import('./compare.js').Comparison;
  plan?: import('./checks/index.js').CheckReport;
  project?: import('./ts/project.js').Inspection;
  execution?: import('./ts/project.js').Execution;
  languageSupport?: ReturnType<typeof import('./languages.js').languageInfo>;
  tools?: Record<string, string | null>;
  history?: { id: string; command: string; created: string; seconds: number; verdict: string }[];
  dashboard?: { path: string; sessions: number; checks: number; skipped: number };
  report?: string;
  profile?: import('./profile.js').ProfileFile;
  actions?: Action[];
};
