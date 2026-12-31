import { readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import type { Findings, HotLine, Progress, Scan, Session } from '../model.js';
import { type Vault, safe } from '../workspace.js';

/** What the parts of the engine share: the project's copies, where progress goes and how a run is stopped. */
export type Host = {
  readonly vault: Vault;
  readonly progress: Progress;
  readonly signal?: AbortSignal;
};

/** The part of a worker request that repeats what `find` ran. */
export function request(s: Session, state: string) {
  return {
    state,
    base: join(state, 'base'),
    argv: s.execution?.argv ?? s.request.argv,
    jsBuild: s.execution?.build,
    jsCheck: s.execution?.typecheck,
    jsImports: s.execution?.imports,
    jsConfig: s.execution?.config,
    jsLinks: s.modules,
    whole: s.request.whole,
    profileCommand: s.request.profileCommand,
    test: s.execution?.test ?? s.request.test,
    workload: s.request.workload,
  };
}
/**
 * A line of code without what its texts say: a query, an address or a key belongs to the reader and is not
 * needed to see what the line does. A text that goes on in the next line is left out up to the end.
 */
export function withoutTexts(code: string) {
  let out = '';
  for (let at = 0; at < code.length;) {
    const mark = /^(?:"""|'''|["'`])/.exec(code.slice(at, at + 3))?.[0];
    // An apostrophe inside a word is no text: don't, Rust's lifetimes and digits as in 1'000.
    if (!mark || (mark === "'" && /[A-Za-z0-9_]{3}$|\d$|[<&]$/.test(code.slice(0, at)))) {
      out += code[at++];
      continue;
    }
    let end = at + mark.length;
    while (end < code.length && !code.startsWith(mark, end)) end += code[end] === '\\' ? 2 : 1;
    const text = code.slice(at + mark.length, end);
    const closed = code.startsWith(mark, end);
    out += mark + (text.length > 4 ? '…' : text) + (closed ? mark : '');
    at = closed ? end + mark.length : code.length;
  }
  return out;
}
/** Adds the text of the lines the time goes to. A file that cannot be read leaves the numbers. */
export function quote(base: string, rows: { file: string; lines?: HotLine[] }[]) {
  const files = new Map<string, string[]>();
  for (const { file, lines } of rows)
    for (const at of lines ?? []) {
      try {
        if (!files.has(file)) {
          const path = safe(base, file);
          files.set(file, statSync(path).size > 4_000_000 ? [] : readFileSync(path, 'utf8').split('\n'));
        }
        const text = files.get(file)![at.line - 1]?.trim();
        const code = text && withoutTexts(text);
        if (code) at.code = code.length > 160 ? code.slice(0, 159) + '…' : code;
      } catch {
        files.set(file, []);
      }
    }
}
/** `base` is the private copy that was measured: the text of a line is read there and never saved. */
export function withCode(found: Findings, base: string): Findings {
  quote(
    base,
    found.findings.flatMap((f) => (f.where ? [{ file: f.where.file, lines: f.lines }] : [])),
  );
  return found;
}
/** The scan without the large tables, for answers. */
export function visibleScan(scan: Scan): Scan {
  const { flame: _, links: _links, functions: _functions, ...other } = scan;
  return { ...other, flame: [], hot: scan.hot.slice(0, 12), issues: scan.issues.slice(0, 12) };
}
