// Installs the packages exactly as npm will deliver them on this system, then uses them.
//   node scripts/smoke.mjs [target/npm] [--offline]
// The folder comes from `node scripts/publish.mjs VERSION DIR --assemble` (or --preflight).
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { parseArgs } from 'node:util';

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: { offline: { type: 'boolean' } },
});
const from = resolve(positionals[0] ?? 'target/npm');
const windows = process.platform === 'win32';
const names = ['fast-anything', `fast-anything-${process.platform}-${process.arch}`];
// A space in the path catches wrong quoting.
const temp = mkdtempSync(join(tmpdir(), 'fast installed '));
const env = { ...process.env, FAST_ANYTHING_HOME: join(temp, 'home') };

// Fixed file names: on Windows npm runs through a shell.
const npm = (args, cwd) =>
  windows
    ? execFileSync('cmd.exe', ['/d', '/c', 'npm', ...args], { cwd, encoding: 'utf8', windowsHide: true })
    : execFileSync('npm', args, { cwd, encoding: 'utf8' });

function brokenLinks(root) {
  const missing = [];
  const pages = readdirSync(root, { recursive: true }).filter((path) => /\.md$/i.test(path));
  for (const page of pages) {
    const source = readFileSync(join(root, page), 'utf8').replace(/^```[^\n]*\n[\s\S]*?^```.*$/gm, '');
    for (const match of source.matchAll(/\]\(\s*<?([^\s)>]+)|\b(?:href|src|srcset)=["']([^"']+)/gi)) {
      const link = (match[1] ?? match[2]).split(/[?#]/)[0];
      if (!link || /^(?:[a-z][\w+.-]*:|\/\/)/i.test(link)) continue;
      if (!existsSync(join(root, dirname(page), decodeURIComponent(link)))) missing.push(`${page} -> ${link}`);
    }
  }
  return missing;
}

/** A minimal MCP client: one JSON message per line. */
function connect(command, args) {
  const child = spawn(command, args, { env, stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true });
  const waiting = new Map();
  let id = 0;
  createInterface({ input: child.stdout }).on('line', (line) => {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
  });
  const send = (message) => child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
  const ask = (method, params) =>
    new Promise((done, fail) => {
      waiting.set(++id, done);
      child.once('exit', () => fail(new Error('The MCP server stopped')));
      send({ id, method, params });
    });
  // The program cannot be deleted while it runs: wait for its end.
  const close = () =>
    new Promise((done) => {
      child.once('exit', done);
      child.stdin.end();
    });
  return { ask, send, close };
}

try {
  const project = join(temp, 'app');
  mkdirSync(project);
  const archives = names.map((name, i) => {
    assert.ok(existsSync(join(from, name, 'package.json')), `missing package ${name}`);
    const to = join(temp, `pack-${i}`);
    mkdirSync(to);
    cpSync(join(from, name), join(temp, `package-${i}`), { recursive: true });
    npm(['pack', '--ignore-scripts', '--silent', '--pack-destination', `./pack-${i}`, `./package-${i}`], temp);
    return `./pack-${i}/${readdirSync(to)[0]}`;
  });
  const offline = values.offline ? ['--offline'] : [];
  npm(['install', '--prefix', 'npm', '--ignore-scripts', '--no-fund', '--no-audit', ...offline, ...archives], temp);
  const root = join(temp, 'npm', 'node_modules', '@el4cteo', 'fast-anything');
  const { version } = JSON.parse(readFileSync(join(root, 'package.json'), 'utf8'));
  assert.ok(!existsSync(join(root, 'bin')), 'the main package must not carry a program');
  assert.deepEqual(brokenLinks(root), [], 'broken links in the package');

  const fast = (...args) => {
    const result = spawnSync(process.execPath, [join(root, 'npm', 'fast.js'), ...args], {
      cwd: project,
      env,
      encoding: 'utf8',
      windowsHide: true,
      timeout: 180000,
    });
    assert.ifError(result.error);
    return result;
  };
  for (const name of ['fast', 'fast-anything']) {
    const shim = `npm\\node_modules\\.bin\\${name}.cmd`;
    const said = windows
      ? execFileSync('cmd.exe', ['/d', '/c', shim, '--version'], { cwd: temp, env, encoding: 'utf8' })
      : execFileSync(join(temp, 'npm', 'node_modules', '.bin', name), ['--version'], { env, encoding: 'utf8' });
    assert.ok(said.includes(version), `${name} --version said ${said}`);
  }
  assert.notEqual(fast('no-such-command').status, 0, 'a wrong command must fail');

  // Find the slow line, make the edit, check it.
  const slow = 'const seen = [];\nfor (let i = 0; i < 60000; i++) if (!seen.includes(i)) seen.push(i);\nconsole.log(seen.length);\n';
  writeFileSync(join(project, 'app.mjs'), slow);
  const found = JSON.parse(fast('find', '--json', '--', 'node', 'app.mjs').stdout);
  assert.equal(found.findings?.[0]?.where?.file, 'app.mjs', JSON.stringify(found).slice(0, 2000));
  const quick = slow.replace('[]', 'new Set()').replace('includes', 'has').replace('push', 'add').replace('length', 'size');
  writeFileSync(join(project, 'app.mjs'), quick);
  const checked = fast('check', '--json');
  assert.equal(checked.status, 0, checked.stdout + checked.stderr);

  const config = JSON.parse(fast('mcp', '--config', 'json').stdout).mcpServers['fast-anything'];
  const server = connect(config.command, config.args);
  const hello = await server.ask('initialize', {
    protocolVersion: '2025-06-18',
    capabilities: {},
    clientInfo: { name: 'smoke', version: '1' },
  });
  assert.equal(hello.result.serverInfo.version, version);
  server.send({ method: 'notifications/initialized' });
  const { tools } = (await server.ask('tools/list', {})).result;
  assert.deepEqual(
    tools.map((tool) => tool.name),
    ['fast_find', 'fast_explain', 'fast_compare', 'fast_check'],
  );
  const explained = await server.ask('tools/call', { name: 'fast_explain', arguments: { focus: '1' } });
  assert.ok(!explained.result.isError, JSON.stringify(explained));
  assert.equal(await server.close(), 0, 'the MCP server must end with its input');
  console.log(`${version} · installed from npm archives: commands, find, check and ${tools.length} MCP tools work`);
} finally {
  rmSync(temp, { force: true, recursive: true, maxRetries: 5 });
}
