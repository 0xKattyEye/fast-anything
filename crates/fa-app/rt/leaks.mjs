// The part of a memory check that has to run inside Node. It reports numbers, project file and line
// of allocations, result digests and short failure codes through files in FAST_LEAK_DIR.
// With job.json there, it calls one function itself. Without, it is preloaded into a server and
// answers request-N.json.
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { Session } from 'node:inspector/promises';
import path from 'node:path';
import { setImmediate as turn } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isProxy } from 'node:util/types';
import { isMainThread } from 'node:worker_threads';

const dir = process.env.FAST_LEAK_DIR;
const limit = 256 * 1024 * 1024;
const root = fs.realpathSync.native(process.cwd());
let ceiling = Infinity;
let initial;
let sampler;
let finished = false;

function publish(file, record) {
  const output = path.join(dir, file);
  fs.writeFileSync(output + '.tmp', JSON.stringify(record), { mode: 0o600 });
  fs.renameSync(output + '.tmp', output);
}

function fail(error) {
  finished = true;
  try {
    publish('failed.json', { error });
  } catch {}
  process.exit(1);
}

// The path within the project, or null.
function source(url) {
  try {
    const file = fs.realpathSync.native(url.startsWith('file:') ? fileURLToPath(url) : url);
    const relative = path.relative(root, file);
    if (relative.startsWith('..') || path.isAbsolute(relative) || !fs.statSync(file).isFile()) return null;
    return relative.split(path.sep).join('/');
  } catch {
    return null;
  }
}

// Sampled bytes still alive, charged to the closest caller in the project.
function liveSites({ head }) {
  const files = new Map();
  const totals = new Map();
  function visit(node, site) {
    const { url, lineNumber } = node.callFrame;
    if (url && !url.startsWith('node:')) {
      if (!files.has(url)) files.set(url, source(url));
      const file = files.get(url);
      site = null;
      if (file && lineNumber >= 0) {
        const key = file + ':' + (lineNumber + 1);
        if (!totals.has(key)) totals.set(key, { file, line: lineNumber + 1, bytes: 0 });
        site = totals.get(key);
      }
    }
    if (site) site.bytes += node.selfSize;
    node.children.forEach((child) => visit(child, site));
  }
  visit(head, null);
  return totals;
}

async function collect() {
  await turn();
  global.gc();
  await turn();
  global.gc();
  const { heapUsed, external, rss } = process.memoryUsage();
  if (heapUsed + external > ceiling) fail('probe');
  return { bytes: heapUsed + external, rss };
}

async function checkpoint(seq, final) {
  const first = !initial;
  if (first) {
    await collect();
    initial = liveSites((await sampler.post('HeapProfiler.getSamplingProfile')).profile);
  }
  // Read the first heap when only the totals above are kept.
  const { bytes, rss } = await collect();
  if (first) ceiling = bytes + limit;
  let sites = [];
  if (final) {
    const current = liveSites((await sampler.post('HeapProfiler.stopSampling')).profile);
    sampler.disconnect();
    for (const [key, site] of current) {
      site.bytes -= initial.get(key)?.bytes ?? 0;
      if (site.bytes > 0) sites.push(site);
    }
    sites = sites.sort((a, b) => b.bytes - a.bytes).slice(0, 8);
  }
  publish('reply-' + seq + '.json', { seq, bytes, rss, sites });
}

function serve() {
  let next = 0;
  let busy = false;
  const timer = setInterval(async () => {
    if (busy) return;
    let request;
    try {
      request = JSON.parse(fs.readFileSync(path.join(dir, 'request-' + next + '.json'), 'utf8'));
    } catch {
      return;
    }
    busy = true;
    next++;
    if (request.final) clearInterval(timer);
    await checkpoint(request.seq, request.final).catch(() => fail('probe'));
    busy = false;
  }, 30);
  timer.unref();
}

// One digest per input. Refuse what JSON would lose, such as a Map written as {}.
function digest(value) {
  if (value === undefined) return 'void';
  let size = 1024 * 1024;
  let nodes = 100000;
  function check(item, depth) {
    if (--nodes < 0 || depth > 64 || size < 0) throw 0;
    if (item === null || typeof item === 'boolean' || Number.isFinite(item)) return;
    if (typeof item === 'string') {
      size -= item.length;
      return;
    }
    if (typeof item !== 'object' || isProxy(item) || 'toJSON' in item) throw 0;
    const array = Array.isArray(item);
    const proto = Object.getPrototypeOf(item);
    if (array ? item.length > nodes : proto !== null && proto !== Object.prototype) throw 0;
    const keys = Object.keys(item);
    if (keys.length > nodes || Reflect.ownKeys(item).length !== keys.length + Number(array)) throw 0;
    if (array && (keys.length !== item.length || keys.some((key, i) => key !== String(i)))) throw 0;
    for (const key of keys) {
      const field = Object.getOwnPropertyDescriptor(item, key);
      if (!('value' in field)) throw 0;
      size -= key.length;
      check(field.value, depth + 1);
    }
  }
  check(value, 0);
  const json = JSON.stringify(value);
  if (size < 0 || Buffer.byteLength(json) > 1024 * 1024) throw 0;
  return createHash('sha256').update(json).digest('hex');
}

async function loadFunction({ file, name }) {
  const exports = await import(pathToFileURL(path.resolve(root, file)).href);
  let found = Object.hasOwn(exports, name) ? exports[name] : undefined;
  if (typeof found !== 'function' && Object.hasOwn(exports, 'module.exports')) {
    const whole = exports.default;
    if (typeof whole === 'function' && whole.name === name) found = whole;
    else if (whole && Object.hasOwn(whole, name)) found = whole[name];
  }
  if (typeof found !== 'function') throw 0;
  return found;
}

async function call(job) {
  process.once('uncaughtException', () => fail('target'));
  // The function may call process.exit(0), or wait on a promise nothing will settle.
  process.once('exit', () => {
    if (finished) return;
    process.exitCode = 1;
    try {
      publish('failed.json', { error: 'target' });
    } catch {}
  });
  const target = await loadFunction(job);
  const expected = [];
  const { heapUsed, external } = process.memoryUsage();
  ceiling = heapUsed + external + limit;
  for (let seq = 0; seq <= 10; seq++) {
    for (let i = 0; i < job.iterations; i++) {
      for (const [index, args] of job.inputs.entries()) {
        const result = digest(await target(...structuredClone(args)));
        expected[index] ??= result;
        if (result !== expected[index]) fail('unstable');
        const used = process.memoryUsage();
        if (used.heapUsed + used.external > ceiling) await collect();
      }
    }
    if (seq === 10) publish('results.json', expected);
    await checkpoint(seq, seq === 10).catch(() => fail('probe'));
  }
  finished = true;
  process.exit(0);
}

async function start() {
  if (typeof global.gc !== 'function') fail('probe');
  sampler = new Session();
  sampler.connect();
  await sampler.post('HeapProfiler.startSampling', { samplingInterval: 16384 });
  const file = path.join(dir, 'job.json');
  if (!fs.existsSync(file)) return serve();
  // Not awaited: a module with a top-level await that never settles must still end in 'exit'.
  call(JSON.parse(fs.readFileSync(file, 'utf8'))).catch(() => fail('target'));
}

// Workers and forks inherit the preload. Only the first process measures.
if (isMainThread && dir) {
  delete process.env.FAST_LEAK_DIR;
  await start().catch(() => fail('probe'));
}
