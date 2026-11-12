# M3c: Scope of Official-Account Shards and Misleading Warnings During Key Extraction

Prerequisite: M3b is committed (`5813e36`). User decision (2026-11-12): do not re-extract the `biz_message_0.db` key for now; only change the rule.

## 1. Narrow the relevance of official-account shards

Currently, when `biz_message_N.db` cannot be read, every cross-shard message query is marked `complete=false`, but that shard only stores messages from official accounts.

- Define a "shard relevance" rule, in one central place, reused by query and sync:
  - `biz_message_N`: relevant only to official-account chats (`gh_` prefix, or `chat.kind=official`), global queries (`search` without `--in`, `timeline`, `stats`, `unread` global stats), and the sync ingest status.
  - `message_N`: relevant to all chats (keep the current behavior).
- `history <private chat or group chat>` and `search --in <private chat or group chat>`: a missing `biz_message` key **does not** affect `complete` and produces no warning.
- Official-account `history` and global queries: keep `complete=false` and the warning that names the specific shard.
- `sync pull`: when no event in the batch comes from an official-account table and only `biz_message` is unreadable, report it through `sync status` and a single non-blocking notice; do not mark every batch `complete=false`. Document this in the report and in SKILL.md (say "official-account messages are not synced").
- Tests: add synthetic-database coverage for each case above.

## 2. Misleading warning during sudo key extraction

Real run: under `sudo wx key extract`, the existing Keychain keys cannot be read, so the tool reports "21 encrypted DBs still have no key (8 of them affect chat completeness)" even though 14 keys are actually already in the Keychain.

- Add `key_paths: [relative path...]` to `config.json` (relative paths only, no key values), updated in sync with every Keychain write or migration.
- In the sudo extraction path, compute what is still missing as "matched this time ∪ key_paths". The summary distinguishes "new this time / already present / still missing".
- When the hook captures a key that is already present, state clearly that "no new key was obtained this time".
- The extraction hint should say: a database that is already open will not trigger the hook; to capture it, start extraction at the WeChat login screen and then log in. Change the text only; do not automatically restart WeChat.

## 3. Memory scan record

The real run found 0 matches in the memory scan (WeChat 4.2.0, 270 salt-adjacent candidates). Do not fix this now. Just record it in the "Known limitations" section of `docs/research/m0-findings.md` or the report, without any memory contents.

## Acceptance

- fmt / clippy / test all pass.
- Claude runs local acceptance: `history` on a private chat and on a group chat returns `complete=true`; `history` on an official account returns `complete=false`.

## Deliverable

`docs/reports/M3c.md` with a suggested commit message. Do not commit.
