// Reviews a pull request inside GitHub Actions with bin/fast, built from the target branch.
// The measured code never sees the files and variables that Actions gives to this step.
import { spawnSync } from 'node:child_process';
import { appendFileSync, mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const { env, platform } = process;
const fast = fileURLToPath(new URL(platform === 'win32' ? '../bin/fast.exe' : '../bin/fast', import.meta.url));
const home = mkdtempSync(join(env.RUNNER_TEMP, 'fast-pr-'));
const passed = ['PATH', 'SystemRoot', 'PATHEXT', 'ComSpec'].concat(
  ['EVENT_NAME', 'EVENT_PATH', 'REPOSITORY', 'REPOSITORY_ID', 'ACTOR', 'TRIGGERING_ACTOR'].map((n) => `GITHUB_${n}`),
);
try {
  const result = spawnSync(fast, ['pr', '--github', '--markdown'], {
    encoding: 'utf8',
    env: {
      ...Object.fromEntries(passed.filter((name) => env[name]).map((name) => [name, env[name]])),
      ...{ HOME: home, USERPROFILE: home, TMPDIR: home, TEMP: home, TMP: home, LANG: 'C.UTF-8', CI: 'true' },
    },
    maxBuffer: 2 * 1024 * 1024,
    timeout: 10 * 60 * 1000,
  });
  if (result.stdout) appendFileSync(env.GITHUB_STEP_SUMMARY, result.stdout + '\n');
  process.exitCode = result.status ?? 1;
  if (process.exitCode === 3) console.log('::error title=Fast Anything::This change needs a look. Open the summary.');
  else if (process.exitCode) console.log('::error title=Fast Anything::The review could not finish.');
} finally {
  rmSync(home, { recursive: true, force: true, maxRetries: 4 });
}
