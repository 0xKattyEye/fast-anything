import { createRequire } from 'node:module';
import { idPattern } from './meta.js';
import type { Options } from './model.js';

const load = createRequire(import.meta.url);
const flags = new Set(['quick', 'whole', 'noInfer']);

/**
 * Most commands take a session ID, a command and a few switches. These are checked here with the same
 * rules, so the full schema, which is slow to load, is read only for the rest and for every error.
 */
export function checked(input: Options): Options {
  const plain = Object.entries(input).every(([key, value]) => {
    if (key === 'session') return typeof value === 'string' && idPattern.test(value);
    if (flags.has(key)) return typeof value === 'boolean';
    return key === 'argv' && Array.isArray(value) && [...value].every((arg) => typeof arg === 'string');
  });
  if (plain) return { ...input, ...(input.argv ? { argv: [...input.argv] } : {}) };
  const { options } = load('./model.js') as typeof import('./model.js');
  return options.parse(input);
}
