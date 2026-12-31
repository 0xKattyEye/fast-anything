import { pct } from '../terminal.js';
import { homedir } from 'node:os';

/** How long ago a session was saved, in the largest unit that fits. Older than a month reads as its date. */
export function age(created: string, now = Date.now()) {
  const then = Date.parse(created);
  if (!Number.isFinite(then)) return '';
  const seconds = Math.max(0, (now - then) / 1000);
  if (seconds < 60) return 'just now';
  if (seconds < 3600) return Math.floor(seconds / 60) + ' min ago';
  if (seconds < 86400) return Math.floor(seconds / 3600) + ' h ago';
  const days = Math.floor(seconds / 86400);
  if (days <= 30) return days === 1 ? '1 day ago' : days + ' days ago';
  return new Date(then).toISOString().slice(0, 10);
}
export const shortenHome = (path: string) =>
  path.startsWith(homedir()) ? '~' + path.slice(homedir().length) : path;

// Describe the difference between medians. Only the worker decides whether it
// is reliable enough to accept, and a zero baseline has no percentage change.
export function difference(before: number, after: number, format: (n: number) => string) {
  const delta = Math.abs(before - after);
  if (!delta) return 'No change';
  const amount = format(delta) + (after < before ? ' less' : ' more');
  if (!before) return amount;
  const share = delta / before;
  return amount + ' (' + (share < 0.0005 ? '<0.1%' : pct(share)) + ')';
}
