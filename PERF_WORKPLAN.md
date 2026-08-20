# Performance Work Plan — Top 5 Issues

Reference: [PERF_REVIEW.md](./PERF_REVIEW.md) issues #1–#8

## Sequencing rationale

The phases are ordered by **dependency and risk**, not strictly by severity:

- **Phase 1 (config cache)** is independent, touches a single module, and unblocks measurable wins on every other phase (since every phase calls `Config::global().get_param()`). Do it first.
- **Phase 2 (locks)** must come before Phase 3 (clones), because the clone fix often changes lock scopes — doing them in the opposite order means rework.
- **Phase 3 (clones)** is a prerequisite for Phase 4 (decomposition): you can't safely split `agent.rs` while it's full of deep clones that implicitly share state.
- **Phase 4 (decomposition + state machine)** is the largest refactor and depends on 2 & 3 being stable.
- **Phase 5 (session storage)** is independent of 1–4 and can be done in parallel with Phase 4 if resourced.

Each phase is independently shippable. Do not merge a phase without its verification passing.

---

## Phase 1 — In-memory config cache (#1)

**Goal**: Eliminate disk reads + YAML parsing on every `Config::global().get_param()` call.

**Files**:
- `crates/goose/src/config/base.rs`

### Tasks

1. **Add a cached values store** to `Config`:
   - `cached_values: Mutex<HashMap<String, (Value, SystemTime)>>` keyed by config key.
   - `last_load: Mutex<Option<(Mapping, SystemTime)>>` for the merged file mapping.
2. **Implement timestamp-based invalidation** in `load()`:
   - Track mtime of every config file consulted (the global file + any profile files).
   - On `load()`, stat each file; if no mtime changed, return the cached `Mapping`.
   - On any change, rebuild the mapping and clear `cached_values`.
3. **Cache `get_param` results**:
   - After a successful deserialize, store `(Value, now)` in `cached_values`.
   - On hit, re-deserialize from the cached `Value` (cheap) rather than re-parsing YAML.
   - Invalidate the per-key entry when `load()` detects a file change.
4. **Preserve env-var precedence**: env vars already short-circuit before `load()` — keep that path unchanged so env overrides always win.
5. **Add a `Config::invalidate()`** entry point for explicit invalidation (used by `set_param` and any code that writes config files).

### Verification

- `cargo test -p goose` — existing config tests must pass.
- Add a new test `config_cache_hit_does_not_read_disk`: call `get_param` twice, assert the second call does not touch the filesystem (use a temp dir + mtime assertion, or a counter on `load()`).
- Add `config_cache_invalidates_on_mtime_change`: write a new value, bump mtime, assert next `get_param` sees it.
- Benchmark: `just record-mcp-tests` should show reduced per-turn overhead (sanity check, not a gate).

### Risks

- **Stale reads** if a file is modified without mtime changing (rare on Linux/macOS; on Windows mtime resolution is coarse). Mitigation: expose `Config::invalidate()` and call it from `set_param` and any writer.
- **Test ordering**: tests that mutate global config can interfere with the cache. Mitigation: tests already use isolated temp configs; add `invalidate()` to test setup.

### Exit criteria

- No `get_param` call path reads from disk more than once per file-mtime change.
- All existing tests pass.
- New cache tests pass.

---

## Phase 2 — Lock contention & locks-held-across-await (#2, #3)

**Goal**: Replace `Mutex` with `RwLock`/`DashMap` for read-heavy state; eliminate locks held across `.await`.

**Files**:
- `crates/goose/src/agents/agent.rs`
- `crates/goose/src/agents/extension_manager.rs`
- `crates/goose/src/config/permission.rs`

### Tasks

#### 2a. Extension manager (`extension_manager.rs`)

1. Replace `extensions: Mutex<HashMap<String, Extension>>` with `DashMap<String, Extension>` (or `RwLock<HashMap>` if `DashMap` adds an unwanted dependency).
2. **Split the tools cache lock from the extensions lock** — they are currently acquired in nested fashion in `add_extension` (lines 1319–1331). Document the lock order: **tools_cache before extensions**, or eliminate the nesting by dropping the extensions guard before calling `invalidate_tools_cache_and_bump_version`.
3. Audit every `.lock().await` site (lines 1060, 1319, 1345, 1370, 1376, 1385, 1390, 1455, 1465, 1520, 1702, 1932, 2102, 2240) and apply the pattern: **extract needed data → drop guard → await**.
4. For `get_all_tools_cached` (lines 1453–1473): take a read lock, clone the `Arc<Vec<Tool>>` out, drop the lock, return.

#### 2b. Agent struct (`agent.rs`)

5. Switch these fields from `Mutex` to `RwLock` (read-heavy, rarely written):
   - `current_goose_mode`
   - `frontend_tools`
   - `frontend_extensions`
   - `frontend_instructions`
6. Keep `Mutex` for genuinely write-heavy/short-critical-section fields: `provider`, `steer_queues`, `final_output_tool`, `container`.
7. For `steer_queues` (lines 538–548, 571–578): acquire the lock once, get the entry, push, drop. The current code re-locks via `steer_queue(session_id).await.lock().await` — collapse to a single acquisition.
8. Audit `final_output_tool` (lines 2373–2375): take the lock, `take()` the value, drop the lock, then process.

#### 2c. Permission manager (`permission.rs`)

9. In `bulk_update_smart_approve_permissions` (lines 119, 183, 210–212): build the new YAML string **inside** the write lock, then `drop(map)` before `fs::write`. Use the atomic write pattern from Phase 5's permission fix (see PERF_REVIEW #19) — but that's a separate concern; here just fix the lock-held-across-I/O.
10. Same for any other `permission_map.write()` followed by `fs::write`.

### Verification

- `cargo clippy --all-targets -- -D warnings` — must pass (clippy has lints for `await_holding_lock`).
- `cargo test -p goose` — all tests pass.
- Add a concurrency stress test: spawn N tasks each calling `get_all_tools_cached` + `add_extension` + `remove_extension` in a loop; assert no deadlock and no panics within a timeout.
- Manual: run `goose session` with multiple concurrent sessions and confirm throughput improvement.

### Risks

- **`DashMap` iteration** yields locks per shard; if any code holds an iterator across `.await`, that's a new bug. Mitigation: collect keys into a `Vec` first, then iterate.
- **`RwLock` writer starvation** under heavy read load. Mitigation: tokio's `RwLock` is write-preferring; verify by reading the tokio docs for the version in use.
- **Lock-order inversion** if 2a.2 is done wrong. Mitigation: write a comment at each lock site documenting the order; add the stress test.

### Exit criteria

- No `await_holding_lock` clippy warnings.
- Stress test passes.
- All existing tests pass.

---

## Phase 3 — Eliminate deep clones in the agent loop (#4)

**Goal**: Replace `Conversation`/`Session`/`Message` deep clones with `Arc` and references.

**Files**:
- `crates/goose/src/agents/agent.rs`
- `crates/goose/src/agents/state_machine/` (apply the same changes for parity)
- `crates/goose/src/session/` (if `Session` needs to become `Arc<Session>`)

### Tasks

1. **Audit the 170+ `.clone()` sites** in `agent.rs` and classify each:
   - **Keep**: cheap clones (`String` keys, small structs), clones needed for `'static` spawn boundaries.
   - **Convert to `Arc`**: large shared data — `Conversation`, `Session`, `Vec<Message>`, `Vec<Tool>`.
   - **Convert to `&`**: read-only access within the same lock scope.
   - **Convert to `Cow`**: conditional clones (e.g., compaction that may or may not mutate).
2. **Make `Conversation` cheaply shareable**:
   - Either wrap call sites in `Arc<Conversation>`, or change `Session` to hold `Arc<Vec<Message>>` internally with COW semantics on mutation.
   - Prefer the `Arc` wrapper at call sites over changing the struct — less invasive.
3. **Compaction path** (lines 2096, 2204, 2233): pass `&Conversation` to the compactor; have it return a new `Conversation` only when it actually compacts (otherwise return the original `Arc`).
4. **Tool-dispatch loop** (lines 2586–2679): the per-iteration clones of `tool_call.name`, `tool_call.arguments` are fine (small). The `provider.clone()` / `model_config.clone()` / `session_manager.clone()` (lines 2204, 2208, 2233) should be `Arc` — these are already likely `Arc`-able since they're shared.
5. **Telemetry serialization** (lines 1132–1146, 1187–1190): build the `serde_json::Value` from references, don't clone `tool_call.arguments` first.
6. **Apply the same changes to `state_machine/`** to maintain parity (per AGENTS.md).

### Verification

- `cargo test -p goose` — all tests pass.
- Add a benchmark (criterion or simple `Instant::now()`) for a 100-message conversation turn; assert clone-related allocations drop (use `dhat` or `tracing-allocator` if available, else manual heap measurement).
- `cargo clippy --all-targets -- -D warnings`.

### Risks

- **`Arc` mutation**: if any code mutates a shared `Arc<Conversation>`, it needs `Arc::make_mut` or to clone-on-write. Audit mutation sites carefully.
- **Lifetime issues**: passing `&Conversation` into async fns can require lifetime annotations that are awkward. Mitigation: clone at the spawn boundary only.
- **State machine parity**: forgetting to mirror a change creates the exact inconsistency AGENTS.md warns about. Mitigation: do agent.rs and state_machine in the same commit; add a parity test if one doesn't exist.

### Exit criteria

- No `Conversation` or `Session` deep clone in a hot path that doesn't strictly need ownership.
- All tests pass.
- Benchmark shows allocation reduction.

---

## Phase 4 — Decompose `agent.rs` & finish state-machine migration (#5, #8)

**Goal**: Split the 5,327-line `Agent` struct into focused components; delete the legacy loop once the state machine is at parity.

**Files**:
- `crates/goose/src/agents/agent.rs`
- `crates/goose/src/agents/state_machine/`
- `crates/goose-agent/` (the new crate)
- `crates/goose/src/agents/mod.rs`

> ⚠️ **This is the largest phase.** Consider doing it as a sequence of small PRs (one extraction per PR) rather than a single big-bang refactor.

### Tasks

#### 4a. Extract shared logic (prerequisite for parity)

1. Move `categorize_tool` (agent.rs:107-115 and state_machine/ops_toolcalling.rs:40-47) into a shared module, e.g. `crates/goose/src/agents/shared/tool_category.rs`.
2. Move hook emission helpers into `crates/goose/src/agents/shared/hooks.rs`.
3. Move tool dispatch helpers into `crates/goose/src/agents/shared/tool_dispatch.rs`.
4. Both the legacy loop and the state machine import from `shared/`. Delete the duplicates.

#### 4b. Extract focused structs from `Agent`

5. **`SessionManager`**: extract session lifecycle methods (`persist_extension_state`, `get_session`, session creation). The `Agent` holds `Arc<SessionManager>`.
6. **`HookManager`**: extract hook registration, emission, and stop-hook logic.
7. **`ToolExecutor`**: extract the tool-dispatch loop, retry logic, and tool-result handling.
8. **`ExtensionCoordinator`**: a thin wrapper over `ExtensionManager` that handles the agent-specific concerns (frontend tools, instructions, container).
9. **`AgentCore`**: the residual — provider, model config, prompts, mode. This is what `Agent` becomes.

Each extraction is its own PR: move code, update imports, run tests, merge.

#### 4c. Finish the state-machine migration

10. Audit the state machine against the legacy loop for **behavioral parity** — every code path in `agent.rs::reply` must have a corresponding state in `state_machine/`. Use the parity test from Phase 3 (or write one if it doesn't exist).
11. Identify any missing states/transitions and implement them in `state_machine/`.
12. Once parity is verified, **flip the default**: `GOOSE_STATE_MACHINE=1` becomes the default; the env var becomes `GOOSE_LEGACY_LOOP=1` to opt back in.
13. After one release cycle with the state machine as default, delete the legacy `reply()` path and the `GOOSE_LEGACY_LOOP` flag. Update AGENTS.md.

### Verification

- After each extraction: `cargo test -p goose` + `cargo clippy --all-targets -- -D warnings`.
- **Parity test**: run the same prompt set through both `GOOSE_STATE_MACHINE=0` and `=1` and assert identical message sequences (allowing for nondeterminism in tool call order — compare the *set* of tool calls and final response). The `goose-self-test.yaml` recipe is the right basis for this.
- `just record-mcp-tests` passes with the state machine enabled.
- Manual: run `goose run --recipe goose-self-test.yaml` with both paths; compare.

### Risks

- **Behavioral drift** between legacy and state machine during the migration. Mitigation: the parity test is mandatory before flipping the default.
- **Big-bang failure**: a single huge PR will not review well and will break. Mitigation: 4a and 4b are sequences of small PRs; 4c is gated on parity.
- **`goose-agent` crate is alpha** (v0.1.0-alpha.6). It may not yet support everything the legacy loop does. Mitigation: 4c.10 explicitly identifies gaps; do not flip the default until gaps are closed.

### Exit criteria

- `agent.rs` is < 1,000 lines (just `AgentCore`).
- No duplicated logic between legacy and state machine.
- State machine is the default path.
- All tests + parity test pass.

---

## Phase 5 — Session storage: pagination, JOIN, UPSERT (#6, #7)

**Goal**: Eliminate N+1 queries, full-history loads, and long write transactions.

**Files**:
- `crates/goose/src/session/session_manager.rs`
- `crates/goose/src/session/last_message_snippet.rs`
- `crates/goose/src/session/migrations/` (if a schema change is needed)

> **Can run in parallel with Phase 4** — different files, no dependency.

### Tasks

#### 5a. Fix N+1 in session list (#6a)

1. Replace `hydrate_last_message_snippets` (one query per session) with a single query using `LEFT JOIN` or a window function:
   ```sql
   SELECT s.*, (
     SELECT content_json FROM messages m
     WHERE m.session_id = s.id
     ORDER BY m.id DESC LIMIT 1
   ) AS last_message_json
   FROM sessions s
   WHERE ... ORDER BY ... LIMIT ? OFFSET ?
   ```
2. Deserialize the snippet in Rust from the joined column.
3. Ensure `messages(session_id, id)` index exists (it should already — verify).

#### 5b. Paginate `get_conversation` (#6b)

4. Add a `get_conversation_paged(session_id, cursor, limit)` method that returns `(Vec<Message>, Option<Cursor>)`.
5. Cursor = `(id, created_timestamp)` of the last returned row; resume with `WHERE (created_timestamp, id) > (?, ?) ORDER BY created_timestamp, id LIMIT ?`.
6. Keep `get_conversation` as a thin wrapper that calls the paged version with a large limit (e.g. 10,000) for backward compatibility — but mark it deprecated and migrate callers.
7. Update the agent loop to load conversation lazily / in pages where possible. (This may require Phase 3's `Arc<Conversation>` work to be landed first so the conversation can be incrementally extended without re-allocating.)

#### 5c. Replace delete+reinsert with UPSERT (#7)

8. Change `replace_conversation_inner` (lines 1884–1922) to use `INSERT ... ON CONFLICT(session_id, message_id) DO UPDATE` (SQLite UPSERT).
9. Track which message IDs are in the new conversation; delete only the missing ones:
   ```sql
   DELETE FROM messages WHERE session_id = ? AND message_id NOT IN (...)
   ```
   For large sets, batch the `NOT IN` clause or use a temp table + `LEFT JOIN ... WHERE t.id IS NULL`.
10. Chunk the UPSERTs into batches of ~500 to keep the transaction short.

#### 5d. Add missing index (#34, related)

11. Add a generated column + index for `json_extract(metadata_json, '$.userVisible')` if the query at lines 1055–1084 is hot. (Lower priority — only if 5a–5c don't resolve the perf issue.)

### Verification

- `cargo test -p goose` — all session tests pass.
- Add test `list_sessions_no_n_plus_1`: use `sqlx::query` logging or a query counter; assert the session list endpoint issues a constant number of queries regardless of session count.
- Add test `get_conversation_paged_returns_cursor`: insert 100 messages, fetch 10, assert cursor + next page.
- Add test `replace_conversation_upsert_preserves_ids`: replace a conversation, assert unchanged messages keep their row IDs (proves UPSERT not delete+insert).
- Benchmark: 1,000-message conversation replace should be < 100ms (was likely seconds).

### Risks

- **Cursor stability**: if messages are inserted between pages, the cursor-based pagination may skip or duplicate. Mitigation: use a snapshot transaction or document that pagination is over a point-in-time view.
- **UPSERT correctness**: SQLite's `ON CONFLICT` requires a unique constraint on `(session_id, message_id)`. Verify the schema has it; add a migration if not.
- **Backward compat**: callers of `get_conversation` expect all messages. Mitigation: the wrapper preserves the old behavior; only migrate hot callers.

### Exit criteria

- Session list is O(1) queries.
- `get_conversation` has a paged variant; hot callers migrated.
- `replace_conversation` uses UPSERT + differential delete.
- All tests pass.

---

## Cross-cutting concerns

### Testing infrastructure to add up front

- **Parity test harness** (needed by Phases 3 & 4): a test that runs a fixed prompt set through both the legacy and state-machine paths and compares outputs. Build this before Phase 3.
- **Concurrency stress test** (needed by Phase 2): spawn N tasks exercising the extension manager and agent locks. Build this before Phase 2.
- **Allocation benchmark** (needed by Phase 3): a criterion bench for a representative turn. Build this before Phase 3.

### Branching & PR strategy

- One branch per phase (or per sub-phase for Phase 4).
- Each PR links to the relevant PERF_REVIEW.md issue number.
- Phase 4 sub-phases (4a, 4b, 4c) are separate PRs; do not combine.
- Run `just check-everything` on every PR.

### What NOT to do

- Do not combine Phase 2 and Phase 3 into one PR — the diff will be unreviewable.
- Do not start Phase 4 before Phase 2 and Phase 3 are merged — the refactor will conflict with the lock/clone changes.
- Do not flip the state-machine default (4c.12) without the parity test passing on the self-test recipe.
- Do not skip `cargo fmt` or clippy on any PR.

---

## Suggested order of execution

```
Phase 1 (config cache) ──┐
                         ├──► Phase 2 (locks) ──► Phase 3 (clones) ──► Phase 4 (decompose + SM)
Phase 5 (session storage) ┘                                                    (parallel with 4)
```

- Phase 1 and Phase 5 can start immediately and in parallel.
- Phase 2 waits on Phase 1 (so lock changes don't conflict with config cache changes in the same files).
- Phase 3 waits on Phase 2.
- Phase 4 waits on Phase 3.
- Phase 5 is independent and can proceed in parallel with Phases 2–4.
