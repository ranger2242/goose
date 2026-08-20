# Goose — Performance & Antipattern Review

Reviewed all five major sections in parallel: core agent loop/state machine, providers, ACP/MCP/extensions, context/session/config, and the desktop UI.

---

## CRITICAL (fix first — highest impact, hit on every request)

### 1. Config file re-read from disk on every `get_param()` call
`crates/goose/src/config/base.rs:733-755`
`Config::global().get_param()` calls `load()` which reads and parses **all** config files from disk on every access. This is called 100+ times across the codebase. Every agent turn pays this cost multiple times.
**Fix**: In-memory cache with timestamp-based invalidation (or a file watcher). Single highest-leverage fix in the codebase.

### 2. Lock contention across the agent hot path
`crates/goose/src/agents/agent.rs:263-288`
The `Agent` struct has 50+ `.lock().await` calls per turn — `provider`, `current_goose_mode`, `frontend_tools`, `frontend_extensions`, `frontend_instructions`, `steer_queues`, `final_output_tool` are all locked sequentially. Same pattern in `crates/goose/src/agents/extension_manager.rs:995-1000` where a single `Mutex<HashMap<String, Extension>>` serializes every tool list/dispatch.
**Fix**: `tokio::sync::RwLock` for read-heavy state (mode, frontend tools, extension registry); `DashMap` for the extension map; batch lock acquisitions; drop guards before `.await`.

### 3. Locks held across `.await` points
`crates/goose/src/agents/extension_manager.rs:1319-1331` and `crates/goose/src/config/permission.rs:140-142` hold mutexes across I/O and async operations. Permission writes hold the `RwLock` write guard across `fs::write`. Extension manager holds the extensions lock across cache invalidation that locks a *different* mutex — classic lock-ordering hazard.
**Fix**: Extract data from lock, drop guard, then do I/O / await. Document lock ordering.

### 4. Excessive cloning of large structs in the agent loop
`crates/goose/src/agents/agent.rs:803-804` — 170+ `.clone()` calls in `agent.rs` alone, including full `Conversation` / `Session` / `Message` clones before compaction, in tool-dispatch loops, and for telemetry. Compounding with #2, every lock acquisition is followed by a deep clone.
**Fix**: `Arc<Conversation>`, `&Message` where ownership isn't needed, `Cow` for conditional clones.

### 5. `agent.rs` god object (5,327 lines, 15+ responsibilities)
`crates/goose/src/agents/agent.rs:263-288`
The `Agent` struct owns provider mgmt, extension mgmt, tool execution, hooks, sessions, retries, compaction, state-machine orchestration, frontend tools, prompts, goal/grind tracking, steer queues, and containers. This is the root cause of #2, #4, and the duplicated logic with the state machine (see #8).
**Fix**: Split into `AgentCore`, `ToolExecutor`, `ExtensionCoordinator`, `SessionManager`, `HookManager`. The new `crates/goose-agent` state machine is the right home for most of this.

### 6. N+1 query in session list + full conversation loads
`crates/goose/src/session/session_manager.rs:2081-2084` — `list_sessions_paged` loads N sessions then calls `hydrate_last_message_snippets` making one DB call per session.
`crates/goose/src/session/session_manager.rs:1801-1837` — `get_conversation` does `fetch_all` with no LIMIT, loading entire histories into memory.
**Fix**: LEFT JOIN for snippets; paginate `get_conversation` (e.g. cursor-based, lazy content loading).

### 7. SQLite write contention from delete-all-then-reinsert
`crates/goose/src/session/session_manager.rs:1884-1922`
`replace_conversation_inner` runs `DELETE FROM messages WHERE session_id = ?` then re-inserts every message inside one `BEGIN IMMEDIATE` transaction. For long conversations this holds the write lock for seconds.
**Fix**: UPSERT / incremental updates / chunked batches.

---

## HIGH (significant impact, fix soon)

### 8. Duplicated logic between legacy loop and state machine
`crates/goose/src/agents/agent.rs:107-115` vs `state_machine/ops_toolcalling.rs:40-47` — `categorize_tool` is duplicated verbatim, along with hook emission and tool dispatch. AGENTS.md already flags the dual-path migration; this is the parity risk materializing.
**Fix**: Extract shared module; finish the migration and delete the legacy path.

### 9. Blocking I/O in async provider code
`crates/goose-providers/src/declarative.rs:277-293` — `load_custom_providers` uses `std::fs::read_dir` / `read_to_string` synchronously, callable from async contexts.
**Fix**: `tokio::fs` or `spawn_blocking`.

### 10. No HTTP connection pooling for MCP extensions
`crates/goose/src/agents/extension_manager.rs:712-719` — each `StreamableHttp` extension builds a fresh `reqwest::Client` per connection (new TLS handshake, no keep-alive).
**Fix**: Shared pooled client at the `ExtensionManager` level.

### 11. HTTP client rebuilt on every header change
`crates/goose-providers/src/api_client.rs:386-403` — `with_headers` calls `rebuild_client()`, discarding the connection pool.
**Fix**: Per-request headers via `RequestBuilder::headers`.

### 12. Token counter recreated on every call
`crates/goose/src/context_mgmt/mod.rs:212-222` — `count_context_tokens` and `check_if_compaction_needed` each call `create_token_counter().await` from scratch. Tokenizer init is async and expensive, and this runs on every turn.
**Fix**: Shared `OnceCell`/lazy global counter (the tokenizer already has one — wire it through).

### 13. Tree-sitter re-parses every file on every call, no cache
`crates/goose/src/agents/platform_extensions/analyze/parser.rs:46-71`
**Fix**: LRU cache keyed by path + mtime (or content hash).

### 14. UI: ChatContext value recreated every render
`ui/desktop/src/contexts/ChatContext.tsx:44-71` — the context `value` object is rebuilt on every render with non-memoized functions, causing all consumers to re-render. Compounded by `setRecipe` spreading the entire `chat` object.
**Fix**: `useMemo` on the value, `useCallback` on every function, functional `setChat` updates.

### 15. UI: 300ms polling for 10s after session creation
`ui/desktop/src/hooks/useNavigationSessions.ts:97-140` — polls session list instead of relying on SSE events the backend already emits.
**Fix**: Drop polling, subscribe to SSE.

### 16. UI: synchronous file I/O in Electron main process
`ui/desktop/src/main.ts:208-209` — `fsSync.readFileSync` / `writeFileSync` for settings, blocking the main process.
**Fix**: `fs.promises` async equivalents.

### 17. UI: synchronous IPC `sendSync` for version
`ui/desktop/src/preload.ts:304-346` — `ipcRenderer.sendSync('get-app-version')` blocks the renderer.
**Fix**: `ipcRenderer.invoke`.

---

## MEDIUM (worth doing, lower blast radius)

### 18. `unwrap()`/`expect()` in production paths
- `crates/goose/src/agents/agent.rs:3912` — `Regex::new(...).unwrap()`
- `crates/goose/src/agents/agent.rs:3991` — `.expect("No provider configured")`
- `crates/goose/src/config/base.rs:614` — `self.guard.lock().unwrap()`
- `crates/goose/src/config/permission.rs:140-142` — `.expect("Failed to serialize permission config")` / `.expect("Failed to write to permission.yaml")`
- `crates/goose-providers/src/http_status.rs:355` — `value.parse().unwrap()`

**Fix**: `?` propagation with `anyhow::Result` (already the codebase convention).

### 19. Non-atomic permission file writes
`crates/goose/src/config/permission.rs:140-142` — direct `fs::write`; a crash mid-write corrupts `permission.yaml`. `config/base.rs:587-608` already does the right thing (temp + rename) — copy that pattern.

### 20. Redundant JSON round-trips in providers
`crates/goose-providers/src/openai.rs:331-345` — response parsed to `Value`, then `from_value(json.clone())` (with a clone). Parse directly to the target type.

### 21. Mutex on read-heavy provider caches
`crates/goose-providers/src/openai.rs:151-271` (`n_ctx_cache`), `crates/goose-providers/src/databricks.rs:62-63` (endpoint info cache), `crates/goose-providers/src/azure_foundry.rs:137-252` (deployments).
**Fix**: `DashMap` or `RwLock` — these are read-heavy, write-rarely.

### 22. Unnecessary large clones in local inference
`crates/goose-local-inference/src/lib.rs:698-699` — `messages.to_vec()` and `tools.to_vec()` per inference call. Pass `Arc` or references to the spawned task.

### 23. Compaction clones every message
`crates/goose/src/context_mgmt/mod.rs:142-146` — `msg.clone().with_metadata(...)` per message. Use in-place mutation.

### 24. Tool metadata update scans 100 rows in Rust
`crates/goose/src/session/session_manager.rs:2548-2583` — fetches 100 messages then scans in app code. Use a SQL query with `json_extract` + an index.

### 25. Missing list virtualization + missing `React.memo`
`ui/desktop/src/components/Layout/NavigationPanel.tsx:367-396` — session list rendered without `react-window`; `SessionRow` (lines 166-220) isn't memoized and gets inline arrow `onClick` handlers (lines 373-376).
**Fix**: `React.memo` on `SessionRow`, `useCallback` handlers, virtualize lists > 50 items.

### 26. `console.log` in production UI
50+ occurrences across `src/main.ts`, `src/utils/recentDirs.ts`, and others. Use a logger that compiles out in production.

### 27. `as unknown as` / `as any` type assertions
`ui/desktop/src/main.ts:168-1564` — multiple unsafe casts. Define proper types.

### 28. `useEffect` with disabled exhaustive-deps
`ui/desktop/src/App.tsx:156-164` — `eslint-disable` on hook deps is a stale-closure landmine. Refactor to satisfy the rule.

---

## LOW (cleanup, do when touching adjacent code)

### 29. Stringly-typed data
- Tool categorization via `rsplit("__")` string matching (`crates/goose/src/agents/agent.rs:107-115`)
- Config keys as bare string literals (`"GOOSE_MODEL"`)
- Model names as `String` with no compile-time checks

**Fix**: Enums / newtypes for tool IDs, config keys, model names.

### 30. Magic numbers without rationale
- `crates/goose/src/agents/agent.rs:83-92` (`DEFAULT_MAX_TURNS = 1000`, `MAX_EMPTY_TURN_RETRIES = 3`)
- Per-provider timeout constants (`600s` repeated in `anthropic.rs`, `openai.rs`, `api_client.rs`)
- `crates/goose/src/context_mgmt/mod.rs:25-376` (`(3 * effective_limit / 20_000).clamp(10, 500)`)

**Fix**: Centralize timeouts; document or make configurable the rest.

### 31. Missing capacity hints
`HashMap::new()` / `Vec::new()` in hot paths across `extension_manager.rs`, `agent.rs`, `formats/openai.rs`. Use `with_capacity` where size is predictable.

### 32. Boolean blindness
`is_subagent`, `manages_own_context`, `did_recovery_compact_this_iteration`, `provider_errored`, `exit_chat`, `supports_cache_control: Option<bool>`. Use enums / `Option<Enum>` where state has >2 cases.

### 33. Dead code
`crates/goose/src/acp/server.rs:134-159` — `ResultExt` trait marked `#[allow(dead_code)]`. Either use it or delete it. Also audit legacy config keys (`CLAUDE_CODE_COMMAND`, `GEMINI_CLI_COMMAND`).

### 34. Missing DB index on `metadata_json` queries
`crates/goose/src/session/session_manager.rs:1055-1084` — queries filter on `json_extract(metadata_json, '$.userVisible')` without an index or generated column.

### 35. Shell output buffered entirely in memory
`crates/goose/src/agents/platform_extensions/developer/shell.rs:530-537` — `ExecutionOutput.lines: Vec<(bool, String)>` collects all output before truncation. Stream with backpressure + early truncation.

### 36. Unbounded steer queues
`crates/goose/src/agents/agent.rs:287-548` — `steer_queues: Mutex<HashMap<String, SteerQueue>>` grows without limit. Add a max size or use a bounded channel.

### 37. Duplicated provider format logic
`formats/openai.rs` (5,274 lines), `formats/anthropic.rs` (2,700 lines), `formats/google.rs`, `formats/ollama.rs` re-implement similar message formatting / streaming / error mapping. Extract shared utilities.

### 38. Inconsistent error handling across providers
Each provider maps errors differently. Standardize via shared conversion utilities.

---

## Summary by section

| Section | Critical | High | Medium | Low |
|---|---|---|---|---|
| Agent loop / state machine | 3 (#2,#4,#5) | 1 (#8) | 1 (#18) | 4 (#29–32, #36) |
| Providers | 0 | 3 (#9,#11,#21 partial) | 3 (#20,#21,#22) | 4 (#29,#30,#37,#38) |
| ACP / MCP / extensions | 1 (#3 partial) | 2 (#10,#13) | 1 (#18) | 2 (#31,#33) |
| Context / session / config | 3 (#1,#6,#7) | 1 (#12) | 3 (#19,#23,#24) | 2 (#30,#34) |
| UI desktop | 0 | 4 (#14–17) | 4 (#25–28) | 0 |

## Top 5 things to do first

1. **Cache config in memory** (#1) — touches every code path, trivial fix, massive payoff.
2. **Fix lock contention + locks-held-across-await** (#2, #3) — switch read-heavy state to `RwLock`/`DashMap`, drop guards before awaiting.
3. **Stop cloning `Conversation`/`Session`/`Message` in the agent loop** (#4) — `Arc` and references.
4. **Decompose `agent.rs` and finish the state-machine migration** (#5, #8) — removes the root cause of #2, #4, #8 and the dual-path maintenance burden AGENTS.md already calls out.
5. **Fix session storage: paginate `get_conversation`, JOIN the snippet query, replace delete+reinsert with UPSERT** (#6, #7) — unblocks multi-session workloads and long conversations.
