// Checks that every manifest, lock file and the changelog name the same version.
//   node scripts/check-release.mjs [--tag v4.5.1]
import assert from 'node:assert/strict';
import { globSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const checkout = fileURLToPath(new URL('..', import.meta.url));

export function checkReleaseVersion({ root = checkout, expected, tag } = {}) {
  const text = (path) => readFileSync(join(root, path), 'utf8').replaceAll('\r\n', '\n');
  const json = (path) => JSON.parse(text(path));
  // The lines of one table of a manifest this repository writes: `name = "value"`.
  const table = (path, name) => {
    const body = text(path).split(/^(?=\[)/m).find((part) => part.startsWith(`[${name}]\n`)) ?? '';
    return Object.fromEntries([...body.matchAll(/^([\w.]+) = "?([^"\n]*)"?$/gm)].map(([, k, v]) => [k, v]));
  };
  const locked = (path) =>
    text(path)
      .split('[[package]]\n')
      .slice(1)
      .filter((part) => !/^source = /m.test(part))
      .map((part) => [part.match(/^name = "(.+)"$/m)[1], part.match(/^version = "(.+)"$/m)[1]]);

  const { version, bin } = json('package.json');
  assert.match(version, /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/);
  if (expected !== undefined)
    assert.equal(version, expected, 'package.json disagrees with the requested version');
  if (tag !== undefined) assert.equal(tag, `v${version}`, 'The release tag and package.json disagree');
  const check = (actual, file) => assert.equal(actual, version, `${file} must specify ${version}`);

  const lock = json('package-lock.json');
  check(lock.version, 'package-lock.json');
  check(lock.packages?.['']?.version, 'package-lock.json packages[""]');
  assert.deepEqual(lock.packages[''].bin, bin, 'package-lock.json disagrees with the npm commands');
  for (const file of ['.claude-plugin/plugin.json', '.codex-plugin/plugin.json'])
    check(json(file).version, file);

  check(table('Cargo.toml', 'workspace.package').version, 'Cargo.toml');
  const crates = globSync('crates/*/Cargo.toml', { cwd: root });
  const own = new Map(locked('Cargo.lock'));
  assert.ok(crates.length > 0 && own.size === crates.length, 'Cargo.lock disagrees with the crates');
  for (const file of crates) {
    const crate = table(file, 'package');
    if (crate['version.workspace'] !== 'true') check(crate.version, file);
    check(own.get(crate.name), `Cargo.lock ${crate.name}`);
  }
  check(table('launcher/Cargo.toml', 'package').version, 'launcher/Cargo.toml');
  check(new Map(locked('launcher/Cargo.lock')).get('fast-anything'), 'launcher/Cargo.lock');

  const notes = text('CHANGELOG.md').split(/^## /m).filter((section) => section.startsWith(`${version}\n`));
  assert.ok(
    notes.length === 1 && notes[0].slice(version.length).trim(),
    `CHANGELOG.md needs one section named ## ${version} with text in it`,
  );
  return version;
}

if (import.meta.main) {
  const { values } = parseArgs({ options: { tag: { type: 'string' } } });
  console.log(checkReleaseVersion(values));
}
