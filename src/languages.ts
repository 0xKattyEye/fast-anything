import { costly } from './hot-lines.js';
import { z } from 'zod';
import { extname, relative, isAbsolute, posix } from 'node:path';
import { closeSync, openSync, readFileSync, readSync, statSync } from 'node:fs';
import { git, safe } from './workspace.js';
import { executableLookup } from './toolchains.js';
import type { Hot, Scan } from './model.js';

const extensions: Record<string, string> = {
  python: 'py pyw',
  javascript: 'js mjs cjs jsx',
  typescript: 'ts tsx mts cts',
  ruby: 'rb rake',
  php: 'php phtml',
  java: 'java',
  kotlin: 'kt kts',
  go: 'go',
  rust: 'rs',
  zig: 'zig',
  c: 'c h',
  cpp: 'cpp cc cxx hpp hh hxx',
  cuda: 'cu cuh',
  swift: 'swift',
  csharp: 'cs csx',
  r: 'r',
  powershell: 'ps1 psm1',
  lua: 'lua',
  luau: 'luau',
  julia: 'jl',
  scala: 'scala sc',
  dart: 'dart',
  elixir: 'ex exs',
  erlang: 'erl hrl',
  haskell: 'hs lhs',
  ocaml: 'ml mli',
  clojure: 'clj cljs cljc',
  fsharp: 'fs fsx',
  vb: 'vb',
  perl: 'pl pm',
  shell: 'sh bash zsh fish',
  batch: 'bat cmd',
  fortran: 'f f90 f95 f03 f08',
  nim: 'nim',
  groovy: 'groovy',
  crystal: 'cr',
  objectivec: 'm mm',
  d: 'd di',
  odin: 'odin',
  pascal: 'pas pp',
  gdscript: 'gd',
  solidity: 'sol',
  sql: 'sql',
  css: 'css scss',
  vue: 'vue',
  svelte: 'svelte',
  assembly: 'asm s',
  wasm: 'wat',
  jvm: 'j',
  cobol: 'cob cbl',
  racket: 'rkt',
  scheme: 'scm',
  lisp: 'lisp lsp',
  haxe: 'hx',
  v: 'v',
  tcl: 'tcl',
  gleam: 'gleam',
  elm: 'elm',
  vhdl: 'vhd vhdl',
  verilog: 'sv',
  mojo: 'mojo',
  blood: 'blood',
};
const executables: Record<string, string> = {
  rust: 'rustc',
  c: 'clang',
  cpp: 'clang++',
  kotlin: 'kotlinc',
  swift: 'swiftc',
  jvm: 'java',
  css: 'node',
  scheme: 'scheme',
  tcl: 'tclsh',
  typescript: 'node',
  javascript: 'node',
  csharp: 'dotnet',
  python: 'python',
  powershell: 'pwsh',
  shell: 'sh',
  batch: 'cmd',
  scala: 'scalac',
  elixir: 'elixir',
  erlang: 'erl',
  haskell: 'ghc',
  ocaml: 'ocamlc',
  fsharp: 'dotnet',
  vb: 'dotnet',
  r: 'Rscript',
  objectivec: 'clang',
  gdscript: 'godot',
  luau: 'luau',
  fortran: 'gfortran',
  d: 'dmd',
  pascal: 'fpc',
  solidity: 'solc',
  sql: 'sqlite3',
  cuda: 'nvcc',
  vue: 'node',
  svelte: 'node',
  wasm: 'wat2wasm',
  assembly: 'nasm',
  vhdl: 'ghdl',
  verilog: 'iverilog',
  lisp: 'sbcl',
  clojure: 'clj',
  cobol: 'cobc',
};
const registry = new Map(
  Object.entries(extensions).flatMap(([lang, list]) => list.split(' ').map((ext) => [ext, lang] as const)),
);
export type Level = 'complete' | 'functions' | 'command';
// How much `find` can say. "complete": the function, the line, the cause and what it waits for. A language
// is listed here only when it passes the same test as the others, a slow computation and a wait.
const complete = ['python', 'javascript', 'typescript'];
const functions = [
  'ruby',
  'java',
  'kotlin',
  'go',
  'php',
  'c',
  'cpp',
  'cuda',
  'swift',
  'csharp',
  'r',
  'powershell',
  'rust',
  'blood',
  'dart',
  'lua',
  'scala',
  'shell',
];
export const levels = { complete, functions };
export const levelOf = (name: string): Level =>
  complete.includes(name) ? 'complete' : functions.includes(name) ? 'functions' : 'command';
export const levelText: Record<Level, string> = {
  complete: 'function, line, cause and waits',
  functions: 'the time of each function',
  command: 'the time and resources of the whole command',
};
export function language(file: string) {
  const ext = extname(file).toLowerCase().slice(1);
  return registry.get(ext) ?? (ext || 'source');
}
const alternatives: Record<string, string[]> = {
  c: ['gcc', 'cl'],
  cpp: ['g++', 'cl'],
  rust: ['cargo'],
  python: ['python3', 'py'],
  kotlin: ['gradle', 'java', 'jfr'],
  java: ['javac', 'jfr'],
  scala: ['scala', 'scala-cli', 'sbt', 'java', 'jfr'],
  swift: ['swift'],
  powershell: ['powershell'],
  shell: ['bash'],
  lua: ['lua5.3', 'lua5.4', 'lua5.5'],
  erlang: ['erlc'],
  d: ['ldc2', 'gdc'],
  clojure: ['clojure'],
  scheme: ['chezscheme', 'guile'],
  lisp: ['clisp'],
  gdscript: ['godot4'],
  sql: ['node'],
  assembly: ['as', 'clang'],
  wasm: ['wasmtime'],
  solidity: ['solcjs'],
  verilog: ['verilator'],
};
const hints: Record<string, string> = {
  cuda: 'Times the host functions, with nvcc and a compatible GPU. Work on the GPU is part of the command.',
  csharp: 'Use dotnet run with an SDK project. The first run fetches Roslyn and TraceEvent from NuGet.',
  java: 'Needs a JDK with Flight Recorder (jfr).',
  kotlin: 'Needs a Gradle application and a JDK with Flight Recorder (jfr). Android is not covered.',
  scala: 'Needs a JDK with jfr. Run Scala directly or start compiled classes with java.',
  lua: 'Run a Lua 5.3 or later script directly. Luau is another runtime.',
  dart: 'Run a script on the Dart VM and let main return.',
  swift: 'Use a SwiftPM program or a supported Xcode scheme.',
  shell: 'Needs Bash 5 or later.',
  blood: 'Use a Blood package with Clang 16 or later. A single .blood file runs as a whole.',
  vue: 'Times the JavaScript generated from the components.',
  svelte: 'Times the JavaScript generated from the components.',
};
// How a language is written for a person, where that is not its ID with a capital letter.
const written: Record<string, string> = {
  c: 'C',
  cpp: 'C++',
  csharp: 'C#',
  fsharp: 'F#',
  objectivec: 'Objective-C',
  vb: 'Visual Basic',
  cuda: 'CUDA',
  php: 'PHP',
  r: 'R',
  d: 'D',
  v: 'V',
  powershell: 'PowerShell',
  javascript: 'JavaScript',
  typescript: 'TypeScript',
  ocaml: 'OCaml',
  gdscript: 'GDScript',
  wasm: 'WebAssembly',
  tcl: 'Tcl',
  hdl: 'HDL',
  css: 'CSS',
  cobol: 'COBOL',
};
export const languageName = (id: string) => written[id] ?? id.charAt(0).toUpperCase() + id.slice(1);
const aliases: Record<string, string> = {
  'c++': 'cpp',
  'c#': 'csharp',
  'f#': 'fsharp',
  'objective-c': 'objectivec',
  'objective-c++': 'objectivec',
  'vb.net': 'vb',
  webassembly: 'wasm',
};

export function languageInfo(filter?: string, installed?: Record<string, string | null>) {
  const search = filter?.trim().toLowerCase();
  const key =
    search &&
    (Object.hasOwn(aliases, search)
      ? aliases[search]
      : Object.hasOwn(extensions, search)
        ? search
        : registry.get(search.replace(/^.*\./, '')));
  if (filter !== undefined && !key)
    throw new Error('Unknown language or extension. Run languages to list source families.');
  const available = executableLookup(installed);
  return (key ? [key] : Object.keys(extensions)).map((name) => {
    const tools = [executables[name] ?? name, ...(alternatives[name] ?? [])];
    return {
      language: name,
      name: languageName(name),
      level: levelOf(name),
      extensions: extensions[name]!.split(' '),
      tools,
      onPath: tools.filter(available),
      ...(hints[name] ? { note: hints[name] } : {}),
    };
  });
}
export function protectedSource(file: string) {
  return (
    /(^|\/)(?:fast-(?:service|replay)\.json|(?:check|checks)\.[cm]?[jt]sx?)$/i.test(file) ||
    /(?:Test|Tests|Spec)\.\w+$/.test(file) ||
    /(^|\/)(?:__tests__|tests?|specs?|fixtures?|\.github|\.git|vendor|node_modules|\.venv|target|dist|build)(?:\/|$)|(^|[\/._-])(?:test|spec)(?:[._-]|$)|(?:^|\/)(?:fast\.toml|fast-targets\.json|Cargo\.toml|package\.json|go\.mod|Makefile|CMakeLists\.txt|.*lock(?:\.json)?)$/i.test(
      file,
    )
  );
}
// Patterns that explain CPU time spent in the function that holds them.
const structural = new Set([
  'nested-loop',
  'linear-search-in-loop',
  'sort-in-loop',
  'queue-on-array-in-loop',
  'string-concat-in-loop',
  'regex-compile-in-loop',
  'deep-copy-in-loop',
  'serialize-in-loop',
  'recursion-without-memo',
]);
function trackedPaths(base: string) {
  return git(base, ['ls-files', '-z']).split('\0');
}
function sourcePaths(base: string, paths = trackedPaths(base)) {
  return paths.filter((file) => file && !protectedSource(file));
}
/** File names that by convention hold a benchmark and not the program it measures. */
export const benchmarkFile = /^(?:[\w][\w.-]*[.-])?(?:bench(?:mark)?|perf|workload)\.(?:py|[cm]?[jt]s)$/i;
/**
 * The project source a benchmark file loads, when `file` is one. Such a file decides how much work is
 * measured: an edit there can do less of it and print the same result. A benchmark that holds the
 * measured code itself loads nothing and can be edited.
 */
export function measuredBy(base: string, file: string) {
  if (!benchmarkFile.test(posix.basename(file))) return;
  const loads = readFileSync(safe(base, file), 'utf8')
    .split('\n')
    .filter((line) => /\b(?:import|from|require)\b/.test(line));
  const stem = (path: string) => posix.basename(path).replace(/\.[^.]+$/, '');
  return sourcePaths(base).find((path) => {
    if (path === file || !/\.(?:py|[cm]?[jt]sx?)$/i.test(path)) return false;
    const name = ['index', '__init__'].includes(stem(path)) ? stem(posix.dirname(path)) : stem(path);
    const word = name.replace(/[^\w]/g, '\\$&');
    return !!name && loads.some((line) => new RegExp('(?<![\\w-])' + word + '(?![\\w-])').test(line));
  });
}
// These set a project up, describe it or hold its data. The program does not spend its time in them.
const setupFile =
  /(?:^|\/)(?:package\.(?:blood|swift)|build\.(?:rs|zig|sbt|mill)|(?:build|settings)\.gradle(?:\.kts)?|setup\.py|conftest\.py|mix\.exs|(?:rake|gulp|grunt)file(?:\.\w+)?|[^/]+\.config\.[cm]?[jt]s|[^/]+\.d\.[cm]?ts|[^/]+\.(?:json|csv|tsv|xml|ya?ml|toml|txt|md))$/i;
/** Whether a file holds the program itself: not its benchmarks, checks, set-up or data. */
export function applicationSource(commands: (string[] | undefined)[], locked = new Set<string>()) {
  const key = (word: string) => {
    const path = posix.normalize(word.replaceAll('\\', '/'));
    return process.platform === 'win32' ? path.toLowerCase() : path;
  };
  const excluded = new Set([...locked].map(key));
  for (const command of commands) for (const arg of command ?? []) excluded.add(key(arg));
  return (file: string) =>
    !excluded.has(key(file)) &&
    !setupFile.test(file) &&
    registry.has(extname(file).slice(1).toLowerCase()) &&
    !/(^|[\/._-])(?:bench(?:mark)?s?|perf|workload|fixtures?|checks?)(?:[\/._-]|$)/i.test(file);
}
// A command or a profile can name the executable itself. Inspect only a bounded prefix
// of possible targets, including extensionless scripts, rather than opening the entire tree.
function looksLikeSource(base: string, file: string) {
  try {
    const path = safe(base, file);
    if (!statSync(path).isFile()) return false;
    const fd = openSync(path, 'r');
    try {
      const bytes = Buffer.allocUnsafe(8192);
      const prefix = bytes.subarray(0, readSync(fd, bytes));
      return !prefix.includes(0);
    } finally {
      closeSync(fd);
    }
  } catch {
    return false;
  }
}
/** The rows of a function profile, the worker's or the person's own. */
const profile = z
  .array(
    z.object({
      name: z.string().min(1).max(1000),
      file: z.string().min(1),
      line: z.number().int().nonnegative().default(1),
      calls: z.number().int().nonnegative().nullable().default(null),
      self: z.number().nonnegative(),
      total: z.number().nonnegative().optional(),
      share: z.number().min(0).optional(),
      portable: z.boolean().default(false),
      // Little time of its own and much spread below it: listed for that.
      spans: z.boolean().optional(),
      lines: z
        .array(z.tuple([z.number().int().nonnegative(), z.number().min(0)]))
        .max(40)
        .nullish(),
      // From the code map, for the languages it reads: slow patterns in the function's body.
      smells: z
        .array(
          z.object({ kind: z.string().max(64), line: z.number().int().nonnegative(), detail: z.string() }),
        )
        .max(8)
        .optional(),
    }),
  )
  .max(5000);
export function integrate(scan: Scan, base: string, scenario?: string) {
  if (scan.level === 'replay') return;
  scan.notes = scan.notes
    .filter((note) => !note.startsWith('Whole-workload verification compares'))
    .map((note) => note.replace(/^Using whole-workload evidence\. /, 'No function was timed: '));
  const paths = trackedPaths(base);
  const files = sourcePaths(base, paths);
  const args = scan.profileArgv ?? [];
  const hints = new Set(args.map((a) => a.replaceAll('\\', '/').replace(/^\.\//, '')));
  const scenarioKey = scenario
    ?.replaceAll('\\', '/')
    .replace(/^(\.\/)+/, '')
    .toLowerCase();
  const checked = new Map<string, boolean>();
  const text = (file: string) => {
    if (!checked.has(file)) checked.set(file, looksLikeSource(base, file));
    return checked.get(file)!;
  };
  const sources = files.filter(
    (path) =>
      path.toLowerCase() !== scenarioKey &&
      (registry.has(extname(path).slice(1).toLowerCase()) || hints.has(path)) &&
      (!hints.has(path) || text(path)),
  );
  scan.files = sources.length;
  scan.languages = [...new Set(sources.map(language))];
  const candidates: Hot[] = [];
  const spans = new Set<Hot>();
  const patterns = new Map<Hot['symbol'], { kind: string; line: number; detail: string }[]>();
  // Only measured profiles need to match rows against the tracked files.
  let tracked: Set<string> | undefined;
  for (const h of profile.parse(scan.functions ?? [])) {
    if (!h.file || !h.name) continue;
    const file = (isAbsolute(h.file) ? relative(base, h.file) : h.file)
      .replaceAll('\\', '/')
      .replace(/^\.\//, '');
    tracked ??= new Set(files);
    if (!tracked.has(file) || !text(file)) continue;
    const share = Math.max(0, Math.min(1, h.share ?? (scan.seconds > 0 ? h.self / scan.seconds : 0)));
    const symbol = { file, name: h.name, line: h.line };
    if (h.smells?.length) patterns.set(symbol, h.smells);
    candidates.push({
      symbol,
      pure: h.portable,
      known: true,
      share,
      ...(h.lines?.length ? { lines: h.lines } : {}),
      self: h.self,
      total: h.total ?? h.self,
      calls: h.calls,
      distinct: null,
    });
    if (h.spans) spans.add(candidates.at(-1)!);
  }
  delete scan.functions;
  if (candidates.length) {
    scan.languages = [...new Set([...scan.languages, ...candidates.map((h) => language(h.symbol.file))])];
    scan.level = 'profile';
    scan.probes = 1;
    scan.symbols = candidates.length;
    // Functions with little time of their own follow when the work below them is spread over many.
    scan.hot = candidates.sort((a, b) => b.self - a.self).filter((h, i) => i < 40 || spans.has(h));
    scan.issues = scan.hot
      .filter((h) => h.share >= 0.02)
      .slice(0, 8)
      .map((h) => {
        // A slow pattern in the measured function names the cost and points at its line.
        const found = costly(
          h,
          (patterns.get(h.symbol) ?? []).filter((s) => structural.has(s.kind)),
        );
        const words = found[0]?.kind.replaceAll('-', ' ');
        return {
          id: 'cpu:' + h.symbol.file + '::' + h.symbol.name,
          kind: found[0]?.kind ?? 'hot-compute',
          title:
            h.symbol.name +
            ' · ' +
            (h.share * 100).toFixed(1) +
            '% measured self time' +
            (words ? ' · ' + words + ' at line ' + found[0]!.line : ''),
          targets: [h.symbol],
          share: h.share,
          strategies: ['algorithm'],
          portable: h.pure,
          ...(found.length
            ? {
                locations: found.map((s) => ({
                  file: h.symbol.file,
                  line: s.line,
                  end_line: s.line,
                  note: s.kind.replaceAll('-', ' ') + ': ' + s.detail,
                })),
              }
            : {}),
          evidence: h.calls === null ? [] : [{ label: 'calls', value: String(h.calls) }],
          risk: 'medium',
        };
      });
  } else {
    // Nothing was timed below the command, so no file is named: that would be a guess.
    scan.level = 'workload';
    scan.hot = [];
  }
}
