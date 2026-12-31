import { existsSync } from 'node:fs';
import { join } from 'node:path';
import type { Session } from './model.js';
import { atomic, read } from './system.js';

const ordinary = 'session.json';
// 4.5.0 kept sessions with a second confirmation under a name of their own. They can still be read.
const names = [ordinary, 'session-confirmation.json'];

export const sessionFile = (dir: string) => names.map((name) => join(dir, name)).find(existsSync);

export function readSession(dir: string) {
  for (const name of names) {
    try {
      const session = read<Session>(join(dir, name));
      session.attempts ??= [];
      return session;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
    }
  }
}

export function saveSession(dir: string, session: Session) {
  atomic(sessionFile(dir) ?? join(dir, ordinary), JSON.stringify(session, null, 2));
}
