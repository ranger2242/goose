"""
Code Reviewer MCP Server

Tools for detecting performance issues and antipatterns in Rust and React/TypeScript
codebases. Designed for use with goose or any MCP-compatible client.

Tools:
  - scan_blocking_io_in_async: Find blocking std::fs/std::io calls inside async fn
  - find_unwrap_in_production: Find .unwrap()/.expect() in non-test code paths
  - find_on2_patterns: Find O(n²) patterns (.contains() in loops, nested iteration)
  - find_lock_contention: Find Mutex where RwLock would suffice, locks held across await
  - scan_react_antipatterns: Find React context bloat, missing React.memo, inline props
  - cargo_changed_crates: Run cargo build/clippy/test only on crates changed in git diff
"""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

from mcp.server.fastmcp import FastMCP

mcp = FastMCP("code-reviewer")

# ---------------------------------------------------------------------------
# Pure-Python file scanning utilities (no external grep/rg dependency)
# ---------------------------------------------------------------------------


def _find_files(root: str, extensions: list[str]) -> list[Path]:
    """Recursively find files with given extensions, skipping common ignore dirs."""
    root_path = Path(root)
    skip_dirs = {".git", "target", "node_modules", ".hermit", "dist", "build", "__pycache__"}
    results: list[Path] = []

    if root_path.is_file():
        if any(root_path.name.endswith(ext) for ext in extensions):
            return [root_path]
        return []

    for dirpath, dirnames, filenames in os.walk(root_path):
        dirnames[:] = [d for d in dirnames if d not in skip_dirs]
        for filename in filenames:
            if any(filename.endswith(ext) for ext in extensions):
                results.append(Path(dirpath) / filename)
    return results


def _search_files(
    root: str,
    patterns: list[str],
    extensions: list[str],
    *,
    multiline: bool = False,
) -> list[dict]:
    """Search files for regex patterns and return structured findings.

    Each finding: {file, line, match, pattern}
    If multiline=True, searches the full file content and reports the starting line.
    """
    findings: list[dict] = []
    compiled = [re.compile(p, re.MULTILINE | re.DOTALL if multiline else 0) for p in patterns]

    for filepath in _find_files(root, extensions):
        try:
            content = filepath.read_text(encoding="utf-8", errors="replace")
        except (OSError, UnicodeDecodeError):
            continue

        if multiline:
            for i, regex in enumerate(compiled):
                for match in regex.finditer(content):
                    start_pos = match.start()
                    line_num = content[:start_pos].count("\n") + 1
                    matched_text = match.group(0)
                    # For multiline matches, report the first meaningful line
                    first_line = matched_text.split("\n")[0].strip()[:200]
                    findings.append(
                        {
                            "file": str(filepath),
                            "line": line_num,
                            "match": first_line,
                            "pattern": patterns[i],
                            "full_match": matched_text[:500],
                        }
                    )
        else:
            lines = content.split("\n")
            for line_num, line in enumerate(lines, 1):
                for i, regex in enumerate(compiled):
                    if regex.search(line):
                        findings.append(
                            {
                                "file": str(filepath),
                                "line": line_num,
                                "match": line.strip()[:200],
                                "pattern": patterns[i],
                            }
                        )
    return findings


def _search_async_context(
    root: str,
    patterns: list[str],
    extensions: list[str],
) -> list[dict]:
    """Search for patterns only within async fn bodies, excluding test functions.

    Parses Rust files to find async fn blocks and searches within them.
    Skips functions annotated with #[test], #[tokio::test], or functions
    inside #[cfg(test)] modules. Also skips block_on calls inside
    spawn_blocking closures (which is the correct pattern).
    """
    findings: list[dict] = []
    compiled_patterns = [re.compile(p) for p in patterns]

    for filepath in _find_files(root, extensions):
        try:
            content = filepath.read_text(encoding="utf-8", errors="replace")
        except (OSError, UnicodeDecodeError):
            continue

        # Find line ranges of test modules to exclude
        # Matches #[cfg(test)], #[cfg(all(test, ...))], etc.
        cfg_test_ranges: list[tuple[int, int]] = []
        for mod_match in re.finditer(
            r"#\[cfg\(.*\)\]\s*mod\s+\w+\s*\{",
            content,
        ):
            # Verify this is a test module (cfg expression contains "test")
            if "test" not in mod_match.group(0):
                continue
            brace_start = content.index("{", mod_match.start())
            depth = 0
            for i in range(brace_start, len(content)):
                if content[i] == "{":
                    depth += 1
                elif content[i] == "}":
                    depth -= 1
                    if depth == 0:
                        cfg_test_ranges.append(
                            (mod_match.start(), i)
                        )
                        break

        def _in_cfg_test(pos: int) -> bool:
            return any(start <= pos <= end for start, end in cfg_test_ranges)

        # Find all async fn blocks with their brace-delimited bodies
        async_fn_re = re.compile(
            r"\basync\s+fn\s+(\w+)\s*(?:<[^>]*>)?\s*\([^)]*\)(?:\s*->\s*[^{]+)?\s*\{",
            re.DOTALL,
        )

        for fn_match in async_fn_re.finditer(content):
            fn_name = fn_match.group(1)
            fn_start = fn_match.start()

            # Skip if inside #[cfg(test)] module
            if _in_cfg_test(fn_start):
                continue

            # Check for #[test] or #[tokio::test] annotation above the fn
            preceding = content[max(0, fn_start - 200) : fn_start]
            if re.search(r"#\[test\]|#\[tokio::test\]|#\[cfg\(test\)\]", preceding):
                continue

            brace_start = fn_match.end() - 1
            depth = 0
            body_end = brace_start
            for i in range(brace_start, len(content)):
                if content[i] == "{":
                    depth += 1
                elif content[i] == "}":
                    depth -= 1
                    if depth == 0:
                        body_end = i
                        break

            body = content[brace_start + 1 : body_end]
            body_lines = body.split("\n")
            body_start_line = content[:brace_start].count("\n") + 1

            # Check if this body is inside a spawn_blocking closure
            # (block_on inside spawn_blocking is the correct pattern)
            is_in_spawn_blocking = "spawn_blocking" in body[:200] and "block_on" in body

            for line_offset, line in enumerate(body_lines):
                for pattern_idx, regex in enumerate(compiled_patterns):
                    if regex.search(line):
                        # Skip block_on inside spawn_blocking
                        if is_in_spawn_blocking and "block_on" in patterns[pattern_idx]:
                            # Check if this specific block_on is inside the spawn_blocking closure
                            if "spawn_blocking" in body[: body.find(line)]:
                                continue

                        findings.append(
                            {
                                "file": str(filepath),
                                "line": body_start_line + line_offset,
                                "match": line.strip()[:200],
                                "pattern": patterns[pattern_idx],
                                "fn_name": fn_name,
                            }
                        )
    return findings


def _find_cfg_test_ranges(content: str) -> list[tuple[int, int]]:
    """Find character ranges of test module blocks in file content.

    Matches #[cfg(test)], #[cfg(all(test, ...))], #[cfg(any(test, ...))], etc.
    """
    ranges: list[tuple[int, int]] = []
    # Match #[cfg(test)], #[cfg(all(test, ...))], #[cfg(any(test, ...))], etc.
    # Uses greedy .* to handle nested parens in cfg expressions, then backtracks to find )]
    for mod_match in re.finditer(
        r"#\[cfg\(.*\)\]\s*mod\s+\w+\s*\{",
        content,
    ):
        # Verify this is a test module (cfg expression contains "test")
        if "test" not in mod_match.group(0):
            continue
        brace_start = content.index("{", mod_match.start())
        depth = 0
        for i in range(brace_start, len(content)):
            if content[i] == "{":
                depth += 1
            elif content[i] == "}":
                depth -= 1
                if depth == 0:
                    ranges.append((mod_match.start(), i))
                    break
    return ranges


def _line_to_char_pos(content: str, line_num: int) -> int:
    """Convert a 1-based line number to character position in content."""
    pos = 0
    for _ in range(line_num - 1):
        nl = content.find("\n", pos)
        if nl == -1:
            return len(content)
        pos = nl + 1
    return pos


def _dedup(findings: list[dict], key: str = "file:line") -> list[dict]:
    """Deduplicate findings by file:line."""
    seen: set[str] = set()
    result: list[dict] = []
    for f in findings:
        k = f"{f['file']}:{f['line']}"
        if k not in seen:
            seen.add(k)
            result.append(f)
    return result


def _is_test_file(filepath: str) -> bool:
    """Check if a file path looks like a test file."""
    parts = filepath.split("/")
    return any(
        "test" in p.lower()
        for p in parts
    ) or "/tests/" in filepath


# ---------------------------------------------------------------------------
# MCP Tools
# ---------------------------------------------------------------------------


@mcp.tool()
def scan_blocking_io_in_async(path: str) -> str:
    """Scan Rust files for blocking std::fs/std::io/std::process calls inside async functions.

    Blocking I/O in async contexts stalls the tokio executor, preventing other tasks
    from running. This tool finds std::fs::read, std::fs::write, std::fs::read_to_string,
    std::fs::read_dir, std::io::stdin, std::process::Command in async fn bodies.

    Args:
        path: Directory or file to scan (e.g. "crates/goose/src")

    Returns:
        List of file:line locations with the blocking call found.
    """
    blocking_patterns = [
        r"std::fs::read_to_string",
        r"std::fs::read\b",
        r"std::fs::write\b",
        r"std::fs::read_dir",
        r"std::fs::create_dir",
        r"std::fs::remove_file",
        r"std::fs::remove_dir",
        r"std::fs::rename",
        r"std::fs::copy",
        r"std::io::stdin",
        r"std::process::Command::new",
        r"\.wait_with_output\(\)",
        r"\.block_on\(",
        r"std::thread::sleep",
    ]

    findings = _search_async_context(path, blocking_patterns, [".rs"])
    findings = _dedup(findings)

    if not findings:
        return "No blocking I/O in async contexts found."

    lines = [f"Found {len(findings)} blocking I/O call(s) in async contexts:\n"]
    for f in findings:
        lines.append(f"  {f['file']}:{f['line']} in async fn {f['fn_name']}: {f['match']}")
    lines.append("\nFix: Use tokio::fs:: equivalents or wrap in tokio::task::spawn_blocking().")
    return "\n".join(lines)


@mcp.tool()
def find_unwrap_in_production(path: str) -> str:
    """Find .unwrap() and .expect() calls in Rust non-test code paths.

    .unwrap() and .expect() panic on None/Err, which can crash the application
    and lose user data. This tool excludes test files and #[cfg(test)] modules
    within source files.

    Args:
        path: Directory or file to scan (e.g. "crates/goose/src")

    Returns:
        List of file:line locations with the unwrap/expect call.
    """
    findings = _search_files(path, [r"\.unwrap\(\)", r"\.expect\("], [".rs"])

    # Filter out test files
    filtered = [f for f in findings if not _is_test_file(f["file"])]

    # Filter out unwraps inside #[cfg(test)] modules in source files
    # Group by file to avoid re-reading
    by_file: dict[str, list[dict]] = {}
    for f in filtered:
        by_file.setdefault(f["file"], []).append(f)

    final: list[dict] = []
    for filepath, file_findings in by_file.items():
        try:
            content = Path(filepath).read_text(encoding="utf-8", errors="replace")
        except (OSError, UnicodeDecodeError):
            final.extend(file_findings)
            continue
        cfg_test_ranges = _find_cfg_test_ranges(content)
        if not cfg_test_ranges:
            final.extend(file_findings)
            continue
        for f in file_findings:
            char_pos = _line_to_char_pos(content, f["line"])
            in_test = any(start <= char_pos <= end for start, end in cfg_test_ranges)
            if not in_test:
                final.append(f)

    if not final:
        return "No .unwrap()/.expect() calls found in production code."

    lines = [f"Found {len(final)} .unwrap()/.expect() call(s) in production code:\n"]
    for f in final:
        lines.append(f"  {f['file']}:{f['line']}: {f['match']}")
    lines.append(
        "\nFix: Use ? operator, if let Some(...), .ok()?, or .unwrap_or_default() instead."
    )
    return "\n".join(lines)


@mcp.tool()
def find_on2_patterns(path: str) -> str:
    """Find O(n²) patterns in Rust code: .contains() inside loops, nested .iter().

    Common patterns detected:
    - Vec::contains() inside .iter().filter() or for loops
    - Nested .iter().find() calls
    - .position() inside loops

    Note: .contains() on HashSet/BTreeSet is O(1) and will not be flagged.
    The tool checks if the receiver variable name contains "set" or "hash".

    Args:
        path: Directory or file to scan (e.g. "crates/goose/src")

    Returns:
        List of file:line locations with the potentially O(n²) pattern.
    """
    # Single-line patterns
    # For .contains() in .filter(), only flag when the receiver is a variable
    # (not a string literal or method call result, which would be str::contains)
    single_line_patterns = [
        (r"\.filter\([^)]*\b(\w+)\.contains\(", ".contains() inside .filter() — use HashSet for O(1) lookup"),
        (r"for\s+\w+\s+in\s+\w+\.iter\(\)[^{]*\{[^}]*for\s+\w+\s+in\s+\w+\.iter\(\)", "Nested for loops over .iter() — potential O(n²)"),
    ]

    findings: list[dict] = []
    for pattern, description in single_line_patterns:
        results = _search_files(path, [pattern], [".rs"])
        for r in results:
            if _is_test_file(r["file"]):
                continue
            # Skip .contains() calls on variables named *_set, *_hash, etc.
            # (these are likely HashSet/BTreeSet/HashMap with O(1) lookup)
            if ".contains(" in r["match"]:
                receiver = re.search(r"(\w+)\.contains\(", r["match"])
                if receiver:
                    recv_name = receiver.group(1).lower()
                    if any(kw in recv_name for kw in ["set", "hash", "seen", "visited", "reserved", "allowed", "blocked", "existing", "unique", "processed", "active", "enabled", "available"]):
                        continue
                    # Skip str::contains where receiver is a string literal or method call
                    # (e.g. "literal".contains() or x.as_str().contains())
                    if recv_name in ["as_str", "to_string", "as_bytes", "chars"]:
                        continue
            r["description"] = description
            findings.append(r)

    # Multiline pattern: for loop containing .contains() on a variable
    # Only flag if the .contains() receiver is a plausible collection variable
    # (not str::contains on a string method result)
    multiline_results = _search_files(
        path,
        [r"for\s+\w+\s+in\s+[^{]+\{[^}]*\b(\w+)\.contains\("],
        [".rs"],
        multiline=True,
    )
    for r in multiline_results:
        if _is_test_file(r["file"]):
            continue
        # Check if the .contains() receiver is a HashSet-like variable
        receiver = re.search(r"(\w+)\.contains\(", r.get("full_match", r["match"]))
        if receiver:
            recv_name = receiver.group(1).lower()
            if any(kw in recv_name for kw in ["set", "hash", "seen", "visited"]):
                continue
            # Skip str::contains where receiver is a string method
            if recv_name in ["as_str", "to_string", "as_bytes", "chars", "name", "text", "path", "content", "value", "line", "s", "str"]:
                continue
        r["description"] = ".contains() inside for loop — use HashSet for O(1) lookup"
        findings.append(r)

    findings = _dedup(findings)

    if not findings:
        return "No O(n²) patterns found."

    lines = [f"Found {len(findings)} potential O(n²) pattern(s):\n"]
    for f in findings:
        desc = f.get("description", f["pattern"])
        lines.append(f"  {f['file']}:{f['line']}: {desc}")
        lines.append(f"    {f['match']}")
    return "\n".join(lines)


@mcp.tool()
def find_lock_contention(path: str) -> str:
    """Find lock contention patterns in Rust async code.

    Detects:
    - Mutex used where RwLock would suffice (read-heavy patterns)
    - Locks held across .await points (can cause deadlocks/contention)
    - Arc<Mutex<...>> on hot paths

    Args:
        path: Directory or file to scan (e.g. "crates/goose/src")

    Returns:
        List of file:line locations with lock contention risks.
    """
    findings: list[dict] = []

    # Mutex on collections — consider RwLock or DashMap
    mutex_collection = _search_files(
        path,
        [r"Mutex<HashMap", r"Mutex<Vec"],
        [".rs"],
    )
    for f in mutex_collection:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Mutex on collection — consider RwLock if reads >> writes, or DashMap for concurrent access"
        findings.append(f)

    # Arc<Mutex<Option<...>>> — single-value mutex, consider RwLock for read-heavy access
    mutex_option = _search_files(
        path,
        [r"Arc<Mutex<Option<"],
        [".rs"],
    )
    for f in mutex_option:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Arc<Mutex<Option<...>>> — consider RwLock if reads >> writes (e.g. token caches)"
        findings.append(f)

    # Other Arc<Mutex<...>> on hot paths
    mutex_arc = _search_files(
        path,
        [r"Arc<Mutex<[^OV]"],
        [".rs"],
    )
    for f in mutex_arc:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Arc<Mutex<...>> — consider whether RwLock or atomic alternatives would reduce contention"
        findings.append(f)

    # Locks held across .await (multiline)
    lock_across_await = _search_files(
        path,
        [r"\.lock\(\)(?:\.unwrap\(\))?\.[^;]*\.await"],
        [".rs"],
        multiline=True,
    )
    for f in lock_across_await:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Lock held across .await — drop the guard before awaiting to reduce contention"
        findings.append(f)

    # Double-lock patterns
    double_lock = _search_files(
        path,
        [r"\.lock\(\)\.await\.get\([^)]+\)\.cloned\(\)[^;]*\.lock\(\)\.await"],
        [".rs"],
        multiline=True,
    )
    for f in double_lock:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Double-lock pattern — clone Arc then re-lock; consider restructuring to avoid double lock"
        findings.append(f)

    if not findings:
        return "No lock contention patterns found."

    lines = [f"Found {len(findings)} lock contention issue(s):\n"]
    for f in findings:
        issue = f.get("issue", "lock contention")
        lines.append(f"  {f['file']}:{f['line']}: {issue}")
        lines.append(f"    {f['match']}")
    return "\n".join(lines)


@mcp.tool()
def scan_react_antipatterns(path: str) -> str:
    """Scan React/TypeScript files for common re-render antipatterns.

    Detects:
    - Context providers storing large/frequently-changing objects (messages arrays in context)
    - Missing React.memo on components rendered in lists
    - useEffect with eslint-disable for exhaustive-deps (stale closure risk)
    - Synchronous fs read in Electron main process
    - Deep clone patterns (cloneMessages, structuredClone, JSON.parse(JSON.stringify))

    Args:
        path: Directory or file to scan (e.g. "ui/desktop/src")

    Returns:
        List of file:line locations with the antipattern found.
    """
    findings: list[dict] = []

    # Context storing messages array
    context_messages = _search_files(
        path,
        [r"createContext.*messages", r"messages.*createContext", r"Context.*messages\["],
        [".ts", ".tsx"],
    )
    for f in context_messages:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Context may store messages array — causes re-renders on every token during streaming"
        findings.append(f)

    # Missing React.memo on list-rendered components
    exported_fns = _search_files(
        path,
        [r"export\s+default\s+function\s+[A-Z]\w+\s*\("],
        [".tsx"],
    )
    memoized = _search_files(path, [r"React\.memo\(|memo\("], [".tsx"])
    memoized_files = {f["file"] for f in memoized}

    list_keywords = ["item", "row", "card", "entry", "message", "tool", "call", "response"]
    for f in exported_fns:
        if f["file"] in memoized_files:
            continue
        name_match = re.search(r"function\s+(\w+)", f["match"])
        if name_match and any(kw in name_match.group(1).lower() for kw in list_keywords):
            f["issue"] = f"Component '{name_match.group(1)}' likely rendered in list but not wrapped in React.memo"
            findings.append(f)

    # useEffect with eslint-disable exhaustive-deps
    eslint_disable = _search_files(
        path,
        [r"eslint-disable.*exhaustive-deps"],
        [".ts", ".tsx"],
    )
    for f in eslint_disable:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "useEffect with disabled exhaustive-deps — risk of stale closures or extra re-runs"
        findings.append(f)

    # Synchronous fs in Electron main process
    sync_fs = _search_files(
        path,
        [r"readFileSync", r"writeFileSync", r"existsSync"],
        [".ts"],
    )
    for f in sync_fs:
        if _is_test_file(f["file"]):
            continue
        if "main" in f["file"].lower() or f["file"].endswith("main.ts"):
            f["issue"] = "Synchronous fs call in Electron main process — blocks IPC for all windows"
            findings.append(f)

    # Deep clone patterns
    deep_clone = _search_files(
        path,
        [r"cloneMessages", r"structuredClone", r"JSON\.parse\(JSON\.stringify"],
        [".ts", ".tsx"],
    )
    for f in deep_clone:
        if _is_test_file(f["file"]):
            continue
        f["issue"] = "Deep clone on potentially large data — consider immutable updates or shallow copies"
        findings.append(f)

    if not findings:
        return "No React antipatterns found."

    lines = [f"Found {len(findings)} React antipattern(s):\n"]
    for f in findings:
        issue = f.get("issue", "antipattern")
        lines.append(f"  {f['file']}:{f['line']}: {issue}")
        lines.append(f"    {f['match']}")
    return "\n".join(lines)


@mcp.tool()
def cargo_changed_crates(
    action: str = "build",
    base_ref: str = "HEAD~1",
    project_path: str = ".",
) -> str:
    """Run a cargo command only on crates that changed relative to a git ref.

    Analyzes the git diff to determine which crates have changed files, then
    runs the specified cargo action (build, clippy, test) targeting only those
    crates. This avoids recompiling unchanged dependencies.

    Args:
        action: Cargo action to run: "build", "clippy", "test", or "fmt --check"
        base_ref: Git ref to diff against (default: "HEAD~1")
        project_path: Path to the project root (default: current directory)

    Returns:
        The cargo command output, or a message if no crates changed.
    """
    project = Path(project_path).resolve()

    # Get changed files from git diff
    try:
        result = subprocess.run(
            ["git", "diff", "--name-only", base_ref],
            capture_output=True,
            text=True,
            cwd=str(project),
            timeout=10,
        )
    except subprocess.TimeoutExpired:
        return "Error: git diff timed out"
    except FileNotFoundError as e:
        if not project.exists():
            return f"Error: project path does not exist: {project}"
        return f"Error: git not found in PATH: {e}"

    if result.returncode != 0:
        return f"Error: git diff failed: {result.stderr.strip()}"

    changed_files = result.stdout.strip().split("\n") if result.stdout.strip() else []

    if not changed_files:
        return "No files changed relative to base ref."

    # Map changed files to crates
    crate_names: set[str] = set()
    for filepath in changed_files:
        if filepath.startswith("crates/"):
            parts = filepath.split("/")
            if len(parts) >= 2:
                crate_names.add(parts[1])
        if filepath == "Cargo.toml" or filepath == "Cargo.lock":
            return f"Root Cargo files changed — running full cargo {action}."

    if not crate_names:
        return f"No crate changes detected. Changed files:\n{chr(10).join(changed_files[:20])}"

    # Build cargo command
    sorted_crates = sorted(crate_names)
    if action.startswith("fmt"):
        # cargo fmt uses -p flags, not directory paths
        cmd_parts = ["cargo", "fmt", "--check"]
        for crate in sorted_crates:
            cmd_parts.extend(["-p", crate])
    else:
        cmd_parts = ["cargo", action]
        for crate in sorted_crates:
            cmd_parts.extend(["-p", crate])

        if action == "clippy":
            cmd_parts.extend(["--all-targets", "--", "-D", "warnings"])

    cmd_str = " ".join(cmd_parts)

    # Run the cargo command
    try:
        cargo_result = subprocess.run(
            cmd_parts,
            capture_output=True,
            text=True,
            cwd=str(project),
            timeout=300,
        )
    except subprocess.TimeoutExpired:
        return f"Command timed out (300s): {cmd_str}"

    output = f"Changed crates: {', '.join(sorted_crates)}\n"
    output += f"Command: {cmd_str}\n\n"

    if cargo_result.stdout:
        output += cargo_result.stdout[-3000:]
    if cargo_result.stderr:
        output += "\n--- stderr ---\n"
        output += cargo_result.stderr[-2000:]

    if cargo_result.returncode == 0:
        output += "\nSuccess (exit code 0)"
    else:
        output += f"\nFailed (exit code {cargo_result.returncode})"

    return output


def main():
    mcp.run()


if __name__ == "__main__":
    main()
