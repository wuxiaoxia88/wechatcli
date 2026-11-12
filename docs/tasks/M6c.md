# M6c: SNS regression, internal errors with no diagnostics, acceptance script crash

Prerequisite: M6b code is in the working tree (not committed). See the end of `docs/reports/M6b.md`.

1. **SNS regression**: on the real database, `sns-feed`/`sns-search` return `internal`. Suspected cause: the new code `SELECT tid, user_name, content FROM SnsTimeLine` reads `tid` with `row.get::<_, i64>`, and the real column may be TEXT/BLOB or another type. Read every field leniently (accept integer/text/blob, convert or skip). A single row that fails to read is counted in warnings (category + count) and must not fail the whole query. Add synthetic tests: `tid` as TEXT, as BLOB, and NULL values.
2. **internal errors must be diagnosable**: `Error::from_anyhow` currently drops the underlying cause when it falls back to `internal`. Change it so that:
   - `details.cause_kind` holds the error type category (for example the rusqlite error variant name, the SQLite extended error code, or `InvalidColumnType` with the column index and the declared/actual type name), **never** row values, message text, paths, or wxids.
   - At the daemon level, every `internal` writes one line to `daemon.log` (with the same category, redacted).
   - Add tests: an injected rusqlite type error must produce a recognizable `cause_kind`.
3. **Acceptance script**: `classify()` in `scripts/acceptance.py` must handle `details: null` (`(error.get("details") or {})`), and similar `.get(...).get(...)` chains elsewhere get the same treatment. Add a synthetic test.
4. Add a count-only SNS diagnostic to `examples/sns_counts.rs`: the `typeof()` distribution of each column in `SnsTimeLine` (type name → count). Claude will run it on the local machine.

Acceptance: fmt / clippy / test all green; Claude runs locally: `sns-feed`/`sns-search` no longer `internal`; `scripts/acceptance.py` exit 0.

Deliverable: append a "M6c" section to `docs/reports/M6b.md` (cause, fix, suggested commit message). Do not commit.
