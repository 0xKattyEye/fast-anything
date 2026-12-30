import { coverage, languageInfo, languageName } from '../languages.js';
import { targetMetric } from '../measurements.js';
import type { Progress, View } from '../model.js';
import { version } from '../meta.js';
import { targets } from '../planner.js';
import { bin, tools, worker } from '../system.js';
import { Vault } from '../workspace.js';
import { best, currentAttempt } from './state.js';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

export function languagesView(root: string, name?: string): View {
  const languageSupport = languageInfo(name);
  const one = name ? languageSupport[0] : undefined;
  const message = one
    ? [
        one.language + ' · ' + one.extensions.map((ext) => '.' + ext).join(' '),
        'Profile · ' + one.profile + '   Replay · ' + one.replay,
        'Tools on PATH · ' + (one.onPath.join(', ') || 'none of ' + one.tools.join(', ')),
        one.note,
        ...(one.example ? ['From the package root · ' + one.example] : []),
        'Use --inputs for stdin cases. Use --whole only to skip function timing and replay.',
      ].join('\n')
    : [
        coverage.sources.length + ' recognized source families',
        'Integrated replay · ' + coverage.replay.join(', '),
        'Additional automatic probes for eligible functions · ' + coverage.callProbes.length,
        'Source families with example drivers or stdin cases · ' +
          languageSupport.filter((row) => row.replay === 'driver' && row.example).length,
        'Whole-workload and stdin checks · any executable with deterministic output',
        'Use languages --language NAME or --details for the full matrix.',
      ].join('\n');
  return { action: 'languages', root, languageSupport, support: coverage, message };
}

export async function doctorView(root: string, progress: Progress, signal?: AbortSignal): Promise<View> {
  const languageSupport = languageInfo();
  const info = await tools(signal);
  info.worker = existsSync(bin)
    ? (await worker<{ version: string }>({ op: 'version' }, progress, signal)).version
    : null;
  info.profiler = existsSync(join(bin, '..', 'fa-profiler' + (process.platform === 'win32' ? '.exe' : '')))
    ? 'installed'
    : null;
  return {
    action: 'doctor',
    root,
    tools: info,
    languageSupport,
    support: coverage,
    message:
      'Replay    Python · JavaScript · TypeScript\nCalls     ' +
      coverage.callProbes.map(languageName).join(' · ') +
      ' (eligible functions)\nDriver    --calls with fast-replay.json for other languages\nInputs    --inputs cases.json --focus FILE -- COMMAND for stdin and stdout\nProfile   Ruby · PHP · Go · Java · Kotlin · C · C++ · C# · CUDA · Swift · R · PowerShell · Blood\nWorkload  Any executable with observable output\nPort      ' +
      targets(root)
        .filter((t) => !t.manual)
        .map((t) => languageName(t.language))
        .join(' · ') +
      '\nScope     ' +
      coverage.sources.length +
      ' recognized source families and custom text files\nEngine    ' +
      version,
  };
}

export function historyView(v: Vault): View {
  return {
    action: 'history',
    history: v
      .list()
      .slice(0, 30)
      .map((key) => {
        const s = v.load(key);
        const winner = best(s);
        const timing = winner?.result?.timing;
        return {
          id: s.id,
          command: s.scan.command,
          created: s.created,
          ...(timing && !targetMetric(timing) && timing.speedup > 0 ? { speedup: timing.speedup } : {}),
          verdict: s.delivery
            ? 'interrupted'
            : s.applied
              ? 'applied'
              : s.undone
                ? 'undone'
                : winner
                  ? 'verified'
                  : currentAttempt(s)?.result?.status === 'keep'
                    ? 'inconclusive'
                    : (currentAttempt(s)?.result?.status ?? 'open'),
        };
      }),
  };
}
