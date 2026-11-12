# M3b: Sync Space Usage and Revocation False Positive

Prerequisite: M3 is committed. Real-machine acceptance on 2026-11-12 found the issues below. See the end of `docs/reports/M3.md` for details.

## 1. Compress the journal (D3)

Today a journal row is about 258 bytes, so 500,000 rows come to about 123 MiB, far over the ~30 MB in the design.

- Add dictionary tables: `account(id INTEGER PRIMARY KEY, hash)` and `src_table(id INTEGER PRIMARY KEY, account_id, shard, table)`. The journal, tail, and table_hw tables should hold only the integer `src_table_id`. Use an integer for `event` as well.
- The journal keeps only the fields actually needed: `seq, event, src_table_id, local_id, create_time, sort_seq, server_id`. Indexes must be just enough for the queries. Evaluate whether `server_id`/`sort_seq` can be read back from the source DB in real time; drop them if so, keep them if not, and explain the choice in the report.
- Write a schema v1 → v2 migration with tests. Existing cursors and consumers stay valid after the migration (seq unchanged, epoch unchanged).
- Re-measure bytes per row using the M3 method. Target ≤ 60 bytes/row. Then re-evaluate the default `journal_limit` so the journal fits within the D3 budget, and state the conclusion in the report.

## 2. Truncate the WAL

After the baseline, `state.db-wal` stayed at 8.3 MB while state.db itself was 5 MB.

- Run `PRAGMA wal_checkpoint(TRUNCATE)` immediately after any large write transaction (baseline, backfill, migration, or a single write over a threshold such as 1 MB or 5,000 rows), and run it when the daemon exits normally.
- Never checkpoint while idle (D4 still applies).
- Test: after a baseline, the WAL size is 0 or below a small threshold, and the idle zero-write test still passes.

## 3. Revoked rows must not raise false warnings

When WeChat revokes a message, it rewrites the original row in place as a system message (local_type=10000). When the original `message` event is replayed, the row read live has `kind=revoked` and an empty sender, which triggers `sender_unknown` and sets `complete=false`.

- Do not emit `sender_unknown` for system-type messages (including kind=revoked). Keep the warning for real messages whose sender cannot be resolved.
- When a `message` event has a matching `revoked` event in the journal, or the live read shows the row as revoked, add `revoked: true` to that event so the agent can tell the message was revoked.
- Add tests and update the schema snapshot. Add a note to SKILL.md.

## Acceptance

- fmt / clippy / test all green.
- Claude runs real-machine acceptance locally: after migration, the existing consumer can still pull; measure state.db size; WAL is truncated after baseline; zero writes while idle.

## Deliverable

`docs/reports/M3b.md`, including bytes per row before and after compression and a suggested commit message. Do not commit.
