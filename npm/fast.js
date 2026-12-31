#!/usr/bin/env node
// Starts the `fast` program that npm installed for this system, or the one built in this checkout.
import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { createRequire } from 'node:module';
import { constants } from 'node:os';
import { fileURLToPath } from 'node:url';

const { platform, arch } = process;
const file = platform === 'win32' ? 'fast.exe' : 'fast';
const pack = `@el4cteo/fast-anything-${platform}-${arch}`;

function program() {
  const local = fileURLToPath(new URL(`../bin/${file}`, import.meta.url));
  if (existsSync(local)) return local;
  try {
    return createRequire(import.meta.url).resolve(`${pack}/bin/${file}`);
  } catch {
    return undefined;
  }
}

const path = program();
if (!path) {
  console.error(
    `Fast Anything has no program for ${platform}-${arch} here.\n` +
      `If this system is supported, install again without --omit=optional: npm i -g @el4cteo/fast-anything`,
  );
  process.exit(1);
}
const child = spawn(path, process.argv.slice(2), { stdio: 'inherit' });
// The terminal sends Ctrl+C to both programs. This one waits, so that `fast` can stop what it started.
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP'])
  process.on(signal, () => {
    if (platform !== 'win32' && signal !== 'SIGINT') child.kill(signal);
  });
child.on('error', (error) => {
  console.error(`Could not start ${path}: ${error.message}`);
  process.exit(1);
});
child.on('close', (code, signal) => process.exit(code ?? 128 + (constants.signals[signal] ?? 0)));
