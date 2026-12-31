import { outputWarnings, usedLibraries } from '../insights.js';
import { symbolId } from '../meta.js';
import type { Finding } from '../model.js';
import { quantity } from '../measurements.js';
import {
  amber,
  bold,
  clip,
  columns,
  coral,
  ivory,
  mint,
  muted,
  pct,
  sampleBar,
  time,
} from '../terminal.js';
import { hotLines, type Page } from './page.js';

export const sure = {
  measured: 'Counted during the run',
  likely: 'Time measured, cause read from the code',
  unknown: 'Time measured, cause not known',
};
const spot = (f: Finding) =>
  f.where
    ? f.where.file +
      (f.where.line ? ':' + f.where.line : '') +
      (f.where.function ? '  ' + f.where.function : '')
    : '';

/** One problem in two lines, or with its lines and advice when there is room for them. */
function problem({ w, add, prose }: Page, f: Finding, full: boolean) {
  const bar = w < 60 ? '' : sampleBar(f.share, 12) + '  ';
  add('');
  const left =
    '  ' + coral(String(f.number).padStart(2)) + '  ' + bar + bold(pct(f.share).padStart(6)) + '  ';
  add(left + muted(clip(time(f.seconds) + '  ·  ' + f.label, w - columns(left) - 2)));
  prose(f.title.replaceAll('`', ''), 6, ivory);
  if (f.where) prose(spot(f), 6, muted);
  if (!full) return;
  hotLines(add, f.lines?.slice(0, 3), w);
  prose('Try  ' + f.try, 6, mint);
}

export function find(p: Page) {
  const { v, w, details, add, prose, group, command, fact } = p;
  if (!v.found || !v.scan || v.explanation) return;
  const s = v.scan;
  const n = v.found.findings.length;
  command(s.command, ivory);
  const usage = s.usage;
  prose(
    [
      time(s.seconds),
      usage?.peakBytes ? quantity(usage.peakBytes, 'bytes') + ' of memory' : '',
      usage?.cpuSeconds ? time(usage.cpuSeconds) + ' of CPU' : '',
      s.buildSeconds === undefined ? '' : time(s.buildSeconds) + ' of build, not counted',
    ]
      .filter(Boolean)
      .join('  ·  '),
    2,
    muted,
  );
  for (const warning of outputWarnings(s)) prose(warning, 2, amber);
  if (n) {
    group(n === 1 ? '1 problem' : n + ' problems');
    for (const f of v.found.findings.slice(0, details ? n : 6)) problem(p, f, details || f.number <= 3);
    const hidden = Math.max(0, details ? 0 : n - 6) + v.found.smaller;
    if (hidden) {
      add('');
      prose(hidden + (hidden === 1 ? ' smaller one' : ' smaller ones') + ' not shown.', 2, muted);
    }
  } else {
    prose(v.found.summary, 2, mint);
    const why = s.notes.find((note) => /^(?:No function was timed|The time goes to functions)/.test(note));
    if (why) prose(why, 2, muted);
  }
  if (v.found.account.length > 1 && (details || !n)) {
    group('The whole run');
    for (const part of v.found.account)
      add('  ' + pct(part.share).padStart(6) + '   ' + clip(part.title, w - 13));
  }
  if (details) {
    const libraries = usedLibraries(s);
    if (libraries.length) {
      group('Time inside libraries');
      for (const { name, share, caller } of libraries)
        add(
          '  ' +
            pct(share).padStart(6) +
            '   ' +
            clip(name + (caller ? ', called by ' + caller : ''), w - 13),
        );
    }
    const rows = s.hot.filter((h) => h.self > 0).slice(0, 18);
    if (rows.length) {
      group('Functions  /  own time');
      for (const h of rows) add('  ' + pct(h.share).padStart(6) + '   ' + clip(symbolId(h.symbol), w - 13));
    }
  }
  if (v.found.port) {
    group('A question for you');
    prose(v.found.port.question, 2, ivory);
  }
  const notes = v.found.notes.filter((note) => !outputWarnings(s).includes(note));
  if (details) for (const note of notes) prose(note, 2, amber);
  else if (notes.length && n) {
    add('');
    prose(
      notes.length + (notes.length === 1 ? ' note' : ' notes') + ' about the measurement: add --details.',
      2,
      muted,
    );
  }
  if (details && s.phases)
    fact(
      'Took',
      'copy ' + time(s.phases.snapshotMs / 1000) + ', measuring ' + time(s.phases.workerMs / 1000),
      muted,
    );
}

export function explain({ v, w, details, add, prose, group, fact }: Page) {
  const e = v.explanation;
  if (!e) return;
  const f = e.finding;
  if (f) {
    prose(f.number + '. ' + f.title.replaceAll('`', ''), 2, bold);
    if (f.where) prose(spot(f), 2, muted);
    add('');
    fact('Costs', time(f.seconds) + ', ' + pct(f.share) + ' of the run', coral);
    if (f.upTo)
      fact(
        'At best',
        'the whole run gets about ' + (f.upTo < 10 ? f.upTo.toFixed(1) : f.upTo.toFixed(0)) + '× faster',
        ivory,
      );
    fact('Cause', f.label);
    fact('How sure', sure[f.certainty], f.certainty === 'unknown' ? amber : ivory);
    for (const [i, row] of f.evidence.entries()) fact(i ? '' : 'Seen', row, muted);
  } else if (e.function) prose(e.function.id + ':' + e.function.line, 2, bold);
  if (f?.lines?.length) {
    group('Lines');
    hotLines(add, f.lines, w);
  }
  if (f?.places && f.places.length > 1) {
    group('Places');
    for (const at of f.places) prose(at.file + ':' + at.line + '   ' + at.note.replaceAll('`', ''));
  }
  if (e.function) {
    const x = e.function;
    group('Function  /  ' + x.id);
    fact('Time', time(x.self) + ' on its own, ' + time(x.total) + ' with what it calls');
    if (x.calls)
      fact(
        'Calls',
        x.calls +
          (x.distinct && x.distinct < x.calls ? ', only ' + x.distinct + ' with different arguments' : ''),
      );
    if (x.runtime) fact('Runs as', x.runtime, muted);
  }
  for (const [title, rows] of [
    ['Called by', e.callers],
    ['Calls', e.callees],
  ] as const) {
    if (!rows.length) continue;
    group(title);
    for (const row of rows.slice(0, details ? 6 : 3))
      add('  ' + time(row.seconds).padStart(9) + '   ' + clip(row.id + ':' + row.line, w - 16));
  }
  if (e.io.length) {
    group('Reads, writes and waits');
    for (const row of e.io)
      prose(
        (row.line ? 'Line ' + row.line + '   ' : '') +
          row.count +
          ' × ' +
          row.kind.replaceAll('-', ' ') +
          (row.distinct && row.distinct < row.count ? ', ' + row.distinct + ' different' : '') +
          '   ' +
          time(row.seconds),
      );
  }
  if (f) {
    group('What to do');
    prose(f.try, 2, mint);
  }
  for (const line of e.checks) prose(line);
  if (e.watch.length) {
    group('Keep');
    for (const line of e.watch) prose(line, 2, amber);
  }
  if (v.found?.port) {
    group('A question for you');
    prose(v.found.port.question, 2, ivory);
  }
  if (e.others.length) {
    group('Other problems');
    for (const o of e.others)
      add(
        '  ' +
          String(o.number ?? '').padStart(2) +
          '  ' +
          pct(o.share).padStart(6) +
          '   ' +
          clip(o.title.replaceAll('`', ''), w - 17),
      );
  }
}
