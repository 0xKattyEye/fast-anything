import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { type Level, languageInfo, levelText } from '../languages.js';
import type { Progress, View } from '../model.js';
import { version } from '../meta.js';
import { bin, tools, worker } from '../system.js';
import type { Vault } from '../workspace.js';

const titles: Record<Level, string> = { complete: 'Complete', functions: 'Functions', command: 'Command' };

export function languagesView(root: string, name?: string): View {
  const languageSupport = languageInfo(name);
  const one = name ? languageSupport[0] : undefined;
  const message = one
    ? [
        one.name + ': ' + levelText[one.level] + '.',
        'Files: ' + one.extensions.map((ext) => '.' + ext).join(' '),
        'On this computer: ' + (one.onPath.join(', ') || 'none of ' + one.tools.join(', ')),
        ...(one.note ? [one.note] : []),
      ].join('\n')
    : (['complete', 'functions', 'command'] as const)
        .map((level) => {
          const names = languageSupport.filter((row) => row.level === level).map((row) => row.name);
          return (
            titles[level] +
            ' (' +
            levelText[level] +
            ')\n  ' +
            (level === 'command' ? 'Any other program, in any language.' : names.join(', '))
          );
        })
        .join('\n');
  return { action: 'languages', root, languageSupport, message };
}

export async function doctorView(root: string, progress: Progress, signal?: AbortSignal): Promise<View> {
  const info = await tools(signal);
  const native = existsSync(bin)
    ? (await worker<{ version: string }>({ op: 'version' }, progress, signal)).version
    : null;
  info.worker = native;
  info.profiler = existsSync(join(bin, '..', 'fa-profiler' + (process.platform === 'win32' ? '.exe' : '')))
    ? 'installed'
    : null;
  const ready = native === version && !!info.git && !!info.profiler;
  return {
    action: 'doctor',
    root,
    outcome: ready ? 'ok' : 'needs-input',
    summary: ready
      ? 'Fast Anything ' + version + ' is ready.'
      : !native
        ? 'The native program is missing. Install Fast Anything again.'
        : native !== version
          ? 'The native program is ' +
            native +
            ' and the command is ' +
            version +
            '. Install Fast Anything again.'
          : !info.git
            ? 'Git is missing. Fast Anything needs it to make private copies.'
            : 'The profiler is missing. Install Fast Anything again.',
    tools: info,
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
        const last = s.attempts.at(-1);
        return {
          id: s.id,
          command: s.scan.command,
          created: s.created,
          seconds: s.scan.seconds,
          verdict:
            last?.verdict?.headline ??
            (last?.result
              ? last.result.status === 'keep'
                ? 'Faster, checked by an earlier version.'
                : 'Not proven, checked by an earlier version.'
              : 'Not checked yet.'),
        };
      }),
  };
}
