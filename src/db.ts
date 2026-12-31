import { mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";

export type Db = DatabaseSync;

/**
 * One SQLite file holds everything (sessions, events, OAuth). Each module owns
 * its tables and creates them with `CREATE TABLE IF NOT EXISTS` in its own
 * `migrate(db)`; pass ":memory:" in tests.
 */
export function openDb(file: string): Db {
  if (file !== ":memory:") mkdirSync(dirname(file), { recursive: true });
  const db = new DatabaseSync(file);
  db.exec("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");
  return db;
}

const claims: Db[] = [];

export class StateTaken extends Error {}

/** Holds the state directory for this process until it ends, however it ends. Throws when another one has it. */
export function claimState(dir: string): void {
  mkdirSync(dir, { recursive: true });
  const claim = new DatabaseSync(join(dir, "serve.lock"));
  claim.exec("PRAGMA busy_timeout = 1000;");
  try {
    claim.exec("BEGIN EXCLUSIVE");
  } catch (err) {
    claim.close();
    if ((err as { errcode?: number }).errcode !== 5) throw err;
    throw new StateTaken(`switchboard is already running on ${dir}; stop it first`);
  }
  claims.push(claim);
}
