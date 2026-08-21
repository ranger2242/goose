# Code Reviewer MCP Server

An MCP server with tools for detecting performance issues and antipatterns in Rust and React/TypeScript codebases. Designed for use with goose or any MCP-compatible client.

## Tools

| Tool | Description |
|------|-------------|
| `scan_blocking_io_in_async` | Find blocking `std::fs`/`std::io` calls inside `async fn` bodies |
| `find_unwrap_in_production` | Find `.unwrap()`/`.expect()` in non-test code paths |
| `find_on2_patterns` | Find O(n²) patterns (`.contains()` in loops, nested iteration) |
| `find_lock_contention` | Find `Mutex` where `RwLock` would suffice, locks held across `.await` |
| `scan_react_antipatterns` | Find React context bloat, missing `React.memo`, inline props, sync fs in Electron |
| `cargo_changed_crates` | Run cargo build/clippy/test only on crates changed in git diff |

## Installation

### With goose CLI

```bash
goose session --with-extension "uv run /path/to/mcp-servers/code-reviewer/server.py"
```

### With goose config (~/.config/goose/config.yaml)

```yaml
extensions:
  code-reviewer:
    cmd: uv
    args: ["run", "/path/to/mcp-servers/code-reviewer/server.py"]
    enabled: true
    type: stdio
    timeout: 60
```

### With goose desktop

```
goose://extension?cmd=uv&arg=run&arg=/path/to/mcp-servers/code-reviewer/server.py&timeout=60&id=code-reviewer&name=Code%20Reviewer&description=Rust%20and%20React%20antipattern%20scanner
```

## Requirements

- Python 3.10+
- `mcp` package (`pip install mcp` or `uv run` with auto-install)
- `ripgrep` (`rg`) installed and in PATH
- `cargo` and `git` for the `cargo_changed_crates` tool

## Usage Examples

Ask goose to:
- "Scan crates/goose/src for blocking I/O in async contexts"
- "Find unwrap calls in production code in crates/goose-providers/src"
- "Check for O(n²) patterns in crates/goose-context-management/src"
- "Find lock contention issues in crates/goose/src/agents"
- "Scan ui/desktop/src for React antipatterns"
- "Run clippy on crates changed since main"
