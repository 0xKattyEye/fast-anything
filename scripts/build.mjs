// Builds the `fast` program and puts it in bin/.
//   node scripts/build.mjs [--target RUST_TARGET] [--quick]
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, renameSync, rmSync } from 'node:fs';
import { homedir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const { values } = parseArgs({ options: { target: { type: 'string' }, quick: { type: 'boolean' } } });
const root = fileURLToPath(new URL('..', import.meta.url));

// Native parsers keep their source path in assertions. Remove the private registry folder from it.
function releaseEnv(env) {
  const registry = resolve(env.CARGO_HOME || join(homedir(), '.cargo'), 'registry', 'src');
  const add = (name, flag) => ({ [name]: [env[name], flag].filter(Boolean).join(' ') });
  if (process.platform === 'win32') return { ...env, ...add('CL', `"/d1trimfile:${registry}"`) };
  if (/\s/.test(registry)) return env;
  const map = `-ffile-prefix-map=${registry}=registry`;
  return { ...env, ...add('CFLAGS', map), ...add('CXXFLAGS', map) };
}

const args = ['build', '--locked', '-p', 'fa-app', '--message-format=json-render-diagnostics'];
args.push('--profile', values.quick ? 'quick' : 'release');
if (values.target) args.push('--target', values.target);
const cargo = spawnSync('cargo', args, {
  cwd: root,
  encoding: 'utf8',
  env: values.quick ? process.env : releaseEnv(process.env),
  maxBuffer: 256 * 1024 * 1024,
  stdio: ['ignore', 'pipe', 'inherit'],
});
if (cargo.error) throw cargo.error;
if (cargo.status !== 0) process.exit(cargo.status ?? 1);
const built = cargo.stdout
  .split('\n')
  .filter((line) => line.startsWith('{'))
  .map((line) => JSON.parse(line))
  .find((message) => message.executable && message.target.name === 'fast')?.executable;
if (!built) throw new Error('Cargo did not report the fast program');

const out = join(root, 'bin', basename(built));
const old = `${out}.old-${process.pid}`;
mkdirSync(join(root, 'bin'), { recursive: true });
copyFileSync(built, `${out}.new`);
// Windows cannot replace a running program, but it can rename it.
try {
  renameSync(out, old);
} catch (error) {
  if (error.code !== 'ENOENT') throw error;
}
renameSync(`${out}.new`, out);
try {
  rmSync(old, { force: true });
} catch {
  console.error(`${basename(old)} is still running. Delete it later.`);
}
console.log(out);
