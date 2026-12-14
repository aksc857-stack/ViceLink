// Minimal D1 stand-in on node:sqlite for the tests (same prepare/bind/first/all/run/batch shape).
// Like D1, an ArrayBuffer binds as a BLOB and a BLOB reads back as an array of numbers.
import { DatabaseSync } from "node:sqlite";
import { readFileSync } from "node:fs";

const inArg = (v) => (v instanceof ArrayBuffer ? new Uint8Array(v) : v);
const outRow = (r) => r && Object.fromEntries(Object.entries(r).map(([k, v]) => [k, v instanceof Uint8Array ? Array.from(v) : v]));

export function makeDb(sql = readFileSync(new URL("../schema.sql", import.meta.url), "utf8")) {
  const db = new DatabaseSync(":memory:");
  db.exec(sql);
  const stmt = (sql, args = []) => ({
    bind: (...a) => stmt(sql, a.map(inArg)),
    first: async () => outRow(db.prepare(sql).get(...args)) ?? null,
    all: async () => ({ results: db.prepare(sql).all(...args).map(outRow) }),
    run: async () => ({ meta: { changes: Number(db.prepare(sql).run(...args).changes) } }),
  });
  return { prepare: (sql) => stmt(sql), batch: async (list) => Promise.all(list.map((s) => s.run())), raw: db };
}
