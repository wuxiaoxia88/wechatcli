# M6b: Fix issues found in M6 acceptance

Prerequisite: M6 is committed. Details are at the end of `docs/reports/M6.md`. Record only structure, counts, and error codes; never record content.

1. **Acceptance script classification**: in `scripts/acceptance.py`, restore M2d's `known_key_gaps`. When `complete=false` and every warning is `missing_key` (or the error is `missing_key`), list the case under known gaps with the command and the database's relative path, and do not count it as a failure. A doctor key-coverage item that is missing only optional or official-account databases is also counted as a known gap. Every other `complete=false`, error, or non-envelope output is still a failure. Add synthetic tests.
2. **biz-articles**: when the key for the official-account database is missing it should return `missing_key` (with the relative path), not `internal`. Audit the error mapping of every command for the same "missing key reported as internal" pattern and list the results in the report.
3. **Relevance rule coverage**: route every per-chat command that takes `<chat>` (`members`, `attachments`, `stats`, `export`, `unread` per chat, and so on) through M3c's shard-relevance rule. For non-official chats, an unreadable `biz_message` must not affect `complete`. Global commands (`sessions`, global `unread`, `timeline`) keep the current behavior. Add tests.
4. **SNS partial failures**: on the real database, `sns-search` reports `partial_read_failed` and `sns-feed` reports `complete=false`. Use `sns_counts`, or add a count-only diagnostic example (which tables or rows failed to read, and the error category only, never content), find the cause, and fix it. If the cause is a format unsupported by upstream, keep the warning, use a more specific code (e.g. `sns_unsupported_format`), and document it in the README's known limitations.
5. **Commands that do not need keys**: `--version`, `--help`, `asr status`/`install`, `daemon stop`, and `doctor --disk` must not trigger Keychain migration or reads. Add a subprocess test (empty HOME or a mocked environment) that runs them with no Keychain available and asserts success.

Acceptance: fmt / clippy / test all green; Claude runs `scripts/acceptance.py` locally and it must pass in full (exit 0), with known gaps listed separately.

Deliverable: `docs/reports/M6b.md`, including a suggested commit message. Do not commit.
