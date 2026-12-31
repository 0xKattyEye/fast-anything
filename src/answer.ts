import type { Attempt, Finding, Findings, Session, View } from './model.js';

/** Digits that mean something: a share or a time with sixteen of them only costs an agent tokens. */
const short = (value: unknown): unknown => {
  if (typeof value === 'number') return Number.isInteger(value) ? value : Number(value.toPrecision(4));
  if (Array.isArray(value)) return value.map(short);
  if (value && typeof value === 'object')
    return Object.fromEntries(
      Object.entries(value).flatMap(([key, v]) => (v === undefined ? [] : [[key, short(v)]])),
    );
  return value;
};

/** The first problems with everything needed to edit them, the rest in one line each. */
function finding(f: Finding, full: boolean) {
  const { number, title, label, where, share, seconds, upTo, certainty } = f;
  const head = { number, title, kind: label, where, share, seconds, upTo, certainty };
  if (!full) return head;
  return {
    ...head,
    lines: f.lines?.slice(0, 4).map(({ line, share, code, call }) => ({ line, share, code: code ?? call })),
    ...(f.places && f.places.length > 1 ? { places: f.places } : {}),
    evidence: f.evidence,
    try: f.try,
    keep: f.keep,
  };
}
const found = (all: Findings) => ({
  findings: all.findings.map((f, i) => finding(f, i < 3)),
  smaller: all.smaller || undefined,
  account: all.account.map(({ title, share }) => ({ title, share })),
  port: all.port,
  notes: all.notes.length ? all.notes : undefined,
});
function checked(a: Attempt) {
  const t = a.result?.timing;
  return {
    id: a.id,
    ...a.verdict,
    files: a.paths,
    functions: a.functions,
    time: t && {
      before: t.before,
      after: t.after,
      times: t.speedup,
      low: t.low,
      high: t.high,
      noise: t.noise,
    },
    goal: t?.goal,
    limits: t?.limits,
  };
}
/** The saved runs without their hundreds of samples. */
const session = (s: string | undefined): Session['id'] | undefined => s;

/** One answer for `--json` and for agents: what was found, how sure it is and what to do next. */
export function answer(v: View): Record<string, unknown> {
  const next = v.actions?.map(({ command, tool, title, args }) => ({
    title,
    tool: tool ?? 'fast ' + command,
    args,
  }));
  const out = {
    schema: 2,
    action: v.action,
    outcome: v.outcome ?? 'ok',
    summary: v.summary ?? v.message,
    session: session(v.session),
    ...(v.scan
      ? { command: v.scan.command, seconds: v.scan.seconds, usage: v.scan.usage, level: v.scan.level }
      : {}),
    ...(v.found ? (v.explanation ? { port: v.found.port } : found(v.found)) : {}),
    ...(v.explanation
      ? {
          ...v.explanation,
          finding: v.explanation.finding && finding(v.explanation.finding, true),
          lastCheck: v.check && checked(v.check),
        }
      : v.check
        ? { check: checked(v.check) }
        : {}),
    resources: v.resources,
    scale: v.scale,
    noise: v.noise,
    leaks: v.leaks,
    service: v.service,
    regression: v.regression,
    compare: v.compare,
    plan: v.plan,
    project: v.project,
    languages: v.languageSupport,
    tools: v.tools,
    history: v.history,
    report: v.report,
    dashboard: v.dashboard,
    profile: v.profile,
    next: next?.length ? next : undefined,
  };
  return short(out) as Record<string, unknown>;
}
/** The exit code of a command: 0 fine, 3 not proven or over a limit. */
export const exitCode = (v: View) =>
  v.plan
    ? v.plan.exitCode
    : v.action === 'check' || v.leaks || v.regression
      ? v.outcome === 'failed' || v.outcome === 'unclear' || (v.leaks && v.outcome !== 'ok')
        ? 3
        : 0
      : 0;
