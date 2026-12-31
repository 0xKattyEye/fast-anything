// The npm packages: what they hold, how the launcher behaves, and what stops a wrong release.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkReleaseVersion } from './check-release.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const { version, files, bin } = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
const targets = {
  'x86_64-pc-windows-msvc': 'fast.exe',
  'aarch64-pc-windows-msvc': 'fast.exe',
  'x86_64-unknown-linux-gnu': 'fast',
  'aarch64-unknown-linux-gnu': 'fast',
  'aarch64-apple-darwin': 'fast',
  'x86_64-apple-darwin': 'fast',
};
const folder = (t) => {
  const path = mkdtempSync(join(tmpdir(), 'fast package '));
  t.after(() => rmSync(path, { recursive: true, force: true, maxRetries: 5 }));
  return path;
};
/** A checkout with only what a release needs, so that the tests never touch target/npm. */
function checkout(t) {
  const dir = folder(t);
  for (const name of ['package.json', 'scripts', ...files.filter((name) => !name.includes('*')), 'LICENSE-MIT', 'LICENSE-APACHE'])
    cpSync(join(root, name), join(dir, name), { recursive: true });
  for (const [target, file] of Object.entries(targets)) {
    mkdirSync(join(dir, 'built', `bin-${target}`), { recursive: true });
    writeFileSync(join(dir, 'built', `bin-${target}`, file), target);
  }
  return dir;
}
const publish = (dir, ...args) =>
  spawnSync(process.execPath, [join(dir, 'scripts', 'publish.mjs'), version, join(dir, 'built'), ...args], {
    encoding: 'utf8',
  });

test('seven packages: a launcher without a program, and one program for each system', (t) => {
  const dir = checkout(t);
  mkdirSync(join(dir, 'bin'));
  writeFileSync(join(dir, 'bin', 'fast'), 'a local build');
  const done = publish(dir, '--assemble');
  assert.equal(done.status, 0, done.stderr);
  const out = join(dir, 'target', 'npm');
  assert.equal(readdirSync(out).length, 7);
  const main = JSON.parse(readFileSync(join(out, 'fast-anything', 'package.json'), 'utf8'));
  assert.deepEqual(main.bin, bin);
  assert.equal(main.dependencies, undefined);
  assert.equal(main.scripts, undefined);
  assert.equal(Object.keys(main.optionalDependencies).length, 6);
  assert.ok(!existsSync(join(out, 'fast-anything', 'bin')));
  for (const [name, wanted] of Object.entries(main.optionalDependencies)) {
    const pack = join(out, name.replace('@el4cteo/', ''));
    const { version: given, os, cpu } = JSON.parse(readFileSync(join(pack, 'package.json'), 'utf8'));
    assert.equal(given, wanted);
    assert.equal(name, `@el4cteo/fast-anything-${os[0]}-${cpu[0]}`);
    assert.deepEqual(readdirSync(join(pack, 'bin')), [os[0] === 'win32' ? 'fast.exe' : 'fast']);
  }
});

test('a missing program, a wrong program or no chosen mode stops the release', (t) => {
  const dir = checkout(t);
  assert.match(publish(dir).stderr, /usage:/);
  assert.match(publish(dir, '--preflight').stderr, /is not a \w+-\w+ executable/);
  rmSync(join(dir, 'built', 'bin-aarch64-pc-windows-msvc'), { recursive: true });
  assert.match(publish(dir, '--assemble').stderr, /missing regular file/);
  assert.ok(!existsSync(join(dir, 'target')));
});

test('the launcher passes arguments, text and the exit code on', (t) => {
  const dir = folder(t);
  cpSync(join(root, 'npm'), join(dir, 'npm'), { recursive: true });
  writeFileSync(join(dir, 'package.json'), '{"type":"module"}');
  const start = (...args) =>
    spawnSync(process.execPath, [join(dir, 'npm', 'fast.js'), ...args], { encoding: 'utf8', input: 'given' });
  const missing = start('--version');
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /no program for/);
  // Node itself plays the program: a real executable on every system.
  const native = join(dir, 'node_modules', '@el4cteo', `fast-anything-${process.platform}-${process.arch}`);
  const program = join(native, 'bin', process.platform === 'win32' ? 'fast.exe' : 'fast');
  mkdirSync(join(native, 'bin'), { recursive: true });
  writeFileSync(join(native, 'package.json'), '{}');
  cpSync(process.execPath, program);
  chmodSync(program, 0o755);
  const code = "process.stdin.on('data', (d) => { console.log(d + process.argv[1]); process.exitCode = 37; })";
  const run = start('-e', code, 'with spaces "quoted"');
  assert.equal(run.status, 37, run.stderr);
  assert.equal(run.stdout.trim(), 'givenwith spaces "quoted"');
});

test('every manifest names this version', () => {
  assert.equal(checkReleaseVersion({ expected: version }), version);
  assert.throws(() => checkReleaseVersion({ tag: 'v0.0.1' }), /release tag/);
});
