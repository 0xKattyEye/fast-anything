import { pick } from '../findings.js';
import { factsFor, guidance, outputWarnings } from '../insights.js';
import { symbolId } from '../meta.js';
import type { Explanation, Findings, Hot, Scan } from '../model.js';

const near = (
  rows: { symbol: { file: string; name: string; line: number }; seconds: number }[] | undefined,
) =>
  (rows ?? [])
    .toSorted((a, b) => b.seconds - a.seconds)
    .slice(0, 6)
    .map(({ symbol, seconds }) => ({ id: symbolId(symbol), line: symbol.line, seconds }));

function functionNamed(scan: Scan, focus: string): Hot | undefined {
  const [file, name] = focus.includes('::')
    ? [focus.replaceAll('\\', '/').split('::')[0], focus.split('::').slice(1).join('::')]
    : [undefined, focus];
  return scan.hot.find(
    (h) =>
      (h.symbol.name === name || h.symbol.name.endsWith('.' + name)) && (!file || h.symbol.file === file),
  );
}

/** Everything that is known about one problem, or about a function that is not in the list. */
export function explain(scan: Scan, found: Findings, focus?: string): Explanation {
  const finding = pick(found, focus);
  const where = finding?.where;
  const hot = where?.function
    ? scan.hot.find((h) => h.symbol.file === where.file && h.symbol.name === where.function)
    : focus && !/^#?\d+$/.test(focus)
      ? functionNamed(scan, focus)
      : undefined;
  if (!finding && !hot) {
    if (!focus)
      throw new Error('No problem was found in this session. Nothing takes enough time to explain.');
    throw new Error(
      'No problem ' +
        focus +
        ' in this session. ' +
        (found.findings.length
          ? 'It has 1 to ' + found.findings.length + ', and functions as path::name.'
          : 'The list is empty.'),
    );
  }
  const facts = hot && factsFor(scan, hot);
  const watch = finding ? [finding.keep] : [];
  if (facts?.effects.length)
    watch.push('It also has effects outside its result: ' + facts.effects.join(', ') + '.');
  if (facts?.async) watch.push('It is asynchronous: keep the order that others rely on.');
  if (hot?.runtime) watch.push('It runs as ' + symbolId(hot.runtime) + ', built from this source.');
  // Other causes seen in the same function, beyond the one that costs most.
  const also = (facts?.patterns ?? [])
    .filter((p) => Object.hasOwn(guidance, p.kind) && p.kind !== finding?.kind)
    .slice(0, 3)
    .map((p) => 'Line ' + p.line + ': ' + p.kind.replaceAll('-', ' ') + '. ' + guidance[p.kind]![0]);
  return {
    ...(finding ? { finding } : {}),
    ...(hot
      ? {
          function: {
            id: symbolId(hot.symbol),
            line: hot.symbol.line,
            ...(facts?.endLine ? { endLine: facts.endLine } : {}),
            self: hot.self,
            total: hot.total,
            calls: hot.calls,
            distinct: hot.distinct,
            ...(hot.runtime ? { runtime: symbolId(hot.runtime) } : {}),
          },
        }
      : {}),
    callers: near(facts?.callers),
    callees: near(facts?.callees),
    io: (facts?.io ?? [])
      .slice(0, 8)
      .map(({ kind, line, count, distinct, seconds }) => ({ kind, line, count, distinct, seconds })),
    watch: [...watch, ...outputWarnings(scan)],
    checks: also,
    others: found.findings
      .filter((f) => f !== finding)
      .slice(0, 5)
      .map(({ number, title, share }) => ({ number, title, share })),
  };
}
