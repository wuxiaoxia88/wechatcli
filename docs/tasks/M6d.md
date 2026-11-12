# M6d: MCP tools/call hangs intermittently (blocking-pool starvation)

Prerequisite: M6c code is in the working tree (not committed). Do not touch the M6c scope.

## Symptom (reproduced by Claude locally)

- With a long-lived `wx mcp`, roughly 40% of `tools/call` requests never get a response, and the client times out after 30 minutes. This includes calls that should fail immediately without touching Keychain or the daemon (for example an unknown tool name).
- `tools/list` never hangs in 20 tries; it does not go through `spawn_blocking`.
- Once a request is stuck, the next line arriving on stdin (for example a `ping`) makes the stuck request return immediately.
- Stack sample while stuck: no thread is executing the tool. The blocking pool has only one thread, sitting in `read()` for tokio `Stdin`.

## Root cause

`crates/wx-cli/src/mcp_stdio.rs` reads input with `tokio::io::stdin()`, so a stdin read permanently occupies one thread in tokio's blocking pool. `call_tool` in `crates/wx-cli/src/mcp.rs` puts the tool call into the same pool with `tokio::task::spawn_blocking`.

The tokio 1.52 blocking pool (`runtime/blocking/sharded_queue.rs` + `pool.rs`) has a race:
1. The pool has one idle thread T1, so `num_idle_threads == 1`.
2. After rmcp receives a request, two tasks are pushed almost at once: the next stdin read A, and the tool call B.
3. When B is pushed, T1 has not yet returned from `wait_for_task` and decremented the idle count. B sees "an idle thread exists", only sends `notify_one`, and does not spawn a new thread.
4. If T1 takes A first, it blocks in `read()` until the next line of input arrives. B stays in the queue with no thread to run it.

The existing M5b tests send several requests in a row; later input releases the stuck request, so the tests did not catch this.

## Tasks

1. **Remove the permanently blocking task from the blocking pool.** Read stdin on a dedicated `std::thread` (named for example `wx-mcp-stdin`) that reads line by line and sends lines to `receive()` over a `tokio::sync::mpsc` channel.
   - Keep the existing semantics: EOF is passed as a separate signal, and `receive()` still waits for `pending == 0` before returning `None` (M5b behavior). The ping, phase, and error branches stay the same.
   - `receive()` must stay cancel-safe: rmcp `select!` drops it at any time, so no line may be lost when it is dropped. `mpsc::Receiver::recv` is cancel-safe.
   - Stdout writes may keep using tokio `Stdout` (writes are not permanently blocking). If you also change this, explain why in the report.
2. **Do not occupy the blocking pool with tool calls either.** Change `call_tool` to run on a dedicated thread (`std::thread::spawn` + `tokio::sync::oneshot`), or keep `spawn_blocking` but state in the report why the pool can no longer starve after task 1. Pick one and explain it. A panic must still return `工具执行失败` and must not take down the server.
3. **Keychain startup timeout (secondary).** `keystore::startup()` calls `read_all(&Keychain, ...)` without the `bounded()` protection that `load_keys` has. Wrap it in the same `access_timeout()` so that a Keychain stall in a background process turns into `keychain_timeout` instead of an indefinite hang. Add a unit test (an injected `KeyStore` that blocks; assert a timeout error).
4. **Regression tests (must catch this bug).**
   - Subprocess test: start the real `wx mcp` binary (`env!("CARGO_BIN_EXE_wx")`, with HOME pointing to an empty temporary directory so it never touches the real configuration). Repeat at least 200 times: `initialize` → `notifications/initialized` → a single `tools/call` (unknown tool name, which errors before Keychain or the daemon) → **write nothing more to stdin** → the response must arrive within 5 seconds. Read the response by parsing raw fd lines; do not mix `select` with buffered reading.
   - Variant: use `wx_status` (empty HOME/config, so it should return an error result quickly) and repeat 50 times.
   - Before the fix, run the test against the old code once and record the failure count in the report (to show the test catches the bug). After the fix it must pass 100%.
5. Do not upgrade or downgrade tokio to "work around" the bug. If you also believe a pinned version should be recorded, write it under "遗留问题" in the report.

## Acceptance

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` all green; the regression test from task 4 is not `#[ignore]`.
- Claude verifies locally (with the release build installed to `~/.local/bin/wx`): 50 runs of initialize + a single tools/call with no further input, using a raw-fd probe, with 0 hangs; one real `get_messages` returns normally in Claude Code; `scripts/acceptance.py` exit 0.

## Deliverable

`docs/reports/M6d.md`: cause, fix, regression-test results before and after the fix, and a suggested commit message. Do not commit.
