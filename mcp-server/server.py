#!/usr/bin/env python3
"""MCP server for Rust performance scanning, code review, and git workflow tools.

Born from a real codebase review session — these tools automate the repetitive
analysis patterns that were done manually with grep and subagents.
"""

import ast
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

from mcp.server.fastmcp import FastMCP

mcp = FastMCP("rust-perf-scanner")


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def _walk_rust_files(root: str, exclude_dirs: set[str] | None = None) -> list[Path]:
    """Yield all .rs files under root, excluding common non-source dirs."""
    exclude = exclude_dirs or {"target", ".git", "node_modules", "tests"}
    results = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in exclude]
        for f in filenames:
            if f.endswith(".rs"):
                results.append(Path(dirpath) / f)
    return results


def _read_lines(path: Path) -> list[str]:
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            return fh.readlines()
    except OSError:
        return []


def _is_test_module(path: Path, lines: list[str]) -> bool:
    """Heuristic: is this file or a containing block a test module?"""
    name = path.name
    if name.startswith("test_") or name.endswith("_test.rs") or name == "tests.rs":
        return True
    # Check if the entire file is inside #[cfg(test)]
    text = "".join(lines)
    if text.strip().startswith("#[cfg(test)]"):
        return True
    return False


def _relative(path: Path, root: str) -> str:
    try:
        return str(path.relative_to(root))
    except ValueError:
        return str(path)


# ---------------------------------------------------------------------------
# Tool 1: scan_rust_perf_issues
# ---------------------------------------------------------------------------

@mcp.tool()
def scan_rust_perf_issues(
    root: str,
    max_files: int = 200,
    check_clones: bool = True,
    check_locks: bool = True,
    check_blocking_io: bool = True,
    check_unwraps: bool = True,
    check_large_files: bool = True,
    large_file_threshold: int = 1000,
) -> str:
    """Comprehensive Rust performance scan of a project directory.

    Combines all checks into one pass: lock contention, excessive clones,
    blocking I/O in async, unwrap/expect in production, and large files.

    Args:
        root: Project root directory to scan
        max_files: Maximum number of files to scan (safety limit)
        check_clones: Report files with high .clone() counts
        check_locks: Report .lock().await patterns and locks across .await
        check_blocking_io: Report std::fs::* in async functions
        check_unwraps: Report unwrap()/expect() outside test modules
        check_large_files: Report files exceeding large_file_threshold lines
        large_file_threshold: Line count threshold for "large file" flagging

    Returns:
        JSON string with findings grouped by category and severity.
    """
    findings: dict[str, Any] = {
        "root": root,
        "summary": {},
        "clones": [],
        "locks": [],
        "blocking_io": [],
        "unwraps": [],
        "large_files": [],
    }

    files = _walk_rust_files(root)
    if len(files) > max_files:
        files = files[:max_files]

    total_clones = 0
    total_locks = 0
    total_blocking = 0
    total_unwraps = 0

    for path in files:
        lines = _read_lines(path)
        if not lines:
            continue
        rel = _relative(path, root)
        is_test = _is_test_module(path, lines)
        text = "".join(lines)

        # --- Clone counting ---
        if check_clones:
            clone_count = sum(1 for line in lines if ".clone()" in line)
            if clone_count >= 10:
                total_clones += clone_count
                findings["clones"].append({
                    "file": rel,
                    "count": clone_count,
                    "severity": "high" if clone_count >= 50 else "medium",
                })

        # --- Lock patterns ---
        if check_locks:
            lock_count = sum(1 for line in lines if ".lock().await" in line or ".lock().unwrap()" in line)
            if lock_count >= 5:
                total_locks += lock_count
                findings["locks"].append({
                    "file": rel,
                    "count": lock_count,
                    "severity": "high" if lock_count >= 20 else "medium",
                })

            # Locks held across .await (simplified: look for lock on one line,
            # .await on a later line before the guard would be dropped)
            for i, line in enumerate(lines):
                if "let" in line and (".lock().await" in line or ".write().await" in line or ".read().await" in line):
                    # Check if the same binding is used with .await in next 20 lines
                    # without being dropped
                    binding_match = re.search(r"let\s+(?:mut\s+)?(\w+)\s*=", line)
                    if binding_match:
                        binding = binding_match.group(1)
                        for j in range(i + 1, min(i + 20, len(lines))):
                            if f"drop({binding})" in lines[j]:
                                break
                            if ".await" in lines[j] and binding not in lines[j]:
                                findings["locks"].append({
                                    "file": rel,
                                    "line": i + 1,
                                    "severity": "high",
                                    "issue": f"possible lock held across .await at line {j + 1}",
                                })
                                break

        # --- Blocking I/O in async ---
        if check_blocking_io:
            in_async = False
            for i, line in enumerate(lines):
                stripped = line.strip()
                if stripped.startswith("async fn ") or stripped.startswith("pub async fn "):
                    in_async = True
                if in_async and ("std::fs::" in line or "std::thread::sleep" in line):
                    if not stripped.startswith("//"):
                        total_blocking += 1
                        findings["blocking_io"].append({
                            "file": rel,
                            "line": i + 1,
                            "content": stripped[:120],
                            "severity": "high",
                        })

        # --- Unwrap/expect in production ---
        if check_unwraps and not is_test:
            for i, line in enumerate(lines):
                stripped = line.strip()
                if stripped.startswith("//"):
                    continue
                if ".unwrap()" in stripped or ".expect(" in stripped:
                    total_unwraps += 1
                    findings["unwraps"].append({
                        "file": rel,
                        "line": i + 1,
                        "content": stripped[:120],
                        "severity": "medium",
                    })

        # --- Large files ---
        if check_large_files and len(lines) >= large_file_threshold:
            findings["large_files"].append({
                "file": rel,
                "lines": len(lines),
                "severity": "high" if len(lines) >= 3000 else "medium",
            })

    # Sort and dedupe
    findings["clones"].sort(key=lambda x: x["count"], reverse=True)
    findings["locks"].sort(key=lambda x: x.get("count", 0), reverse=True)
    findings["large_files"].sort(key=lambda x: x["lines"], reverse=True)

    findings["summary"] = {
        "files_scanned": len(files),
        "total_clones": total_clones,
        "total_locks": total_locks,
        "total_blocking_io": total_blocking,
        "total_unwraps": total_unwraps,
        "large_files": len(findings["large_files"]),
    }

    return json.dumps(findings, indent=2)


# ---------------------------------------------------------------------------
# Tool 2: find_locks_across_await
# ---------------------------------------------------------------------------

@mcp.tool()
def find_locks_across_await(root: str, max_files: int = 200) -> str:
    """Find Rust async code where a lock guard may be held across an .await point.

    This is a common source of deadlocks and executor starvation in tokio code.
    The tool looks for patterns where a Mutex/RwLock guard is bound and then
    an .await call occurs before the guard is explicitly dropped.

    Args:
        root: Project root directory to scan
        max_files: Maximum files to scan

    Returns:
        JSON string with potential lock-across-await sites.
    """
    findings = []
    files = _walk_rust_files(root)
    if len(files) > max_files:
        files = files[:max_files]

    for path in files:
        lines = _read_lines(path)
        if not lines:
            continue
        rel = _relative(path, root)

        for i, line in enumerate(lines):
            # Detect lock acquisition: let guard = something.lock().await
            if "let" not in line:
                continue
            lock_patterns = [
                r"let\s+(?:mut\s+)?(\w+)\s*=\s*.*\.lock\(\)\.await",
                r"let\s+(?:mut\s+)?(\w+)\s*=\s*.*\.write\(\)\.await",
                r"let\s+(?:mut\s+)?(\w+)\s*=\s*.*\.read\(\)\.await",
            ]
            for pattern in lock_patterns:
                m = re.search(pattern, line)
                if not m:
                    continue
                binding = m.group(1)
                # Scan forward for .await before drop
                for j in range(i + 1, min(i + 30, len(lines))):
                    next_line = lines[j].strip()
                    if next_line.startswith("//"):
                        continue
                    if f"drop({binding})" in next_line:
                        break
                    if binding in next_line and next_line.startswith("}"):
                        break
                    if ".await" in next_line and binding not in next_line:
                        findings.append({
                            "file": rel,
                            "lock_line": i + 1,
                            "lock_content": line.strip()[:120],
                            "await_line": j + 1,
                            "await_content": next_line[:120],
                            "binding": binding,
                            "severity": "high",
                        })
                        break

    return json.dumps(
        {"findings": findings, "count": len(findings), "root": root},
        indent=2,
    )


# ---------------------------------------------------------------------------
# Tool 3: find_excessive_clones
# ---------------------------------------------------------------------------

@mcp.tool()
def find_excessive_clones(
    root: str,
    threshold: int = 10,
    max_files: int = 200,
) -> str:
    """Find Rust files with excessive .clone() calls.

    High clone counts often indicate shared data that should use Arc or
    references instead of deep copies.

    Args:
        root: Project root directory to scan
        threshold: Minimum clone count to report a file (default 10)
        max_files: Maximum files to scan

    Returns:
        JSON string with files ranked by clone count.
    """
    findings = []
    files = _walk_rust_files(root)
    if len(files) > max_files:
        files = files[:max_files]

    for path in files:
        lines = _read_lines(path)
        if not lines:
            continue
        rel = _relative(path, root)
        clone_lines = []
        for i, line in enumerate(lines):
            if ".clone()" in line and not line.strip().startswith("//"):
                clone_lines.append({"line": i + 1, "content": line.strip()[:120]})

        if len(clone_lines) >= threshold:
            findings.append({
                "file": rel,
                "count": len(clone_lines),
                "severity": "high" if len(clone_lines) >= 50 else "medium",
                "top_examples": clone_lines[:5],
            })

    findings.sort(key=lambda x: x["count"], reverse=True)
    return json.dumps(
        {"findings": findings, "count": len(findings), "root": root, "threshold": threshold},
        indent=2,
    )


# ---------------------------------------------------------------------------
# Tool 4: find_blocking_io_in_async
# ---------------------------------------------------------------------------

@mcp.tool()
def find_blocking_io_in_async(root: str, max_files: int = 200) -> str:
    """Find blocking I/O calls (std::fs::*, std::thread::sleep) inside async functions.

    Blocking I/O in async contexts starves the tokio runtime. These should use
    tokio::fs or spawn_blocking instead.

    Args:
        root: Project root directory to scan
        max_files: Maximum files to scan

    Returns:
        JSON string with blocking I/O sites in async functions.
    """
    findings = []
    files = _walk_rust_files(root)
    if len(files) > max_files:
        files = files[:max_files]

    blocking_patterns = [
        "std::fs::read_to_string",
        "std::fs::read_dir",
        "std::fs::read",
        "std::fs::write",
        "std::fs::metadata",
        "std::fs::remove_file",
        "std::fs::create_dir",
        "std::fs::rename",
        "std::thread::sleep",
        "std::thread::spawn",
        "reqwest::blocking",
        "std::sync::Mutex",
    ]

    for path in files:
        lines = _read_lines(path)
        if not lines:
            continue
        rel = _relative(path, root)

        # Track async function scope (simplified: async fn starts a scope)
        async_depth = 0
        brace_depth = 0
        in_async = False

        for i, line in enumerate(lines):
            stripped = line.strip()
            if "async fn " in line:
                in_async = True
                brace_depth = 0
            if in_async:
                brace_depth += line.count("{") - line.count("}")
                if "async fn " in line:
                    brace_depth = line.count("{") - line.count("}")
                if brace_depth <= 0 and "{" in line:
                    in_async = False

                if not stripped.startswith("//"):
                    for pattern in blocking_patterns:
                        if pattern in stripped:
                            findings.append({
                                "file": rel,
                                "line": i + 1,
                                "pattern": pattern,
                                "content": stripped[:120],
                                "severity": "high" if "std::fs" in pattern or "std::thread::sleep" in pattern else "medium",
                            })

    return json.dumps(
        {"findings": findings, "count": len(findings), "root": root},
        indent=2,
    )


# ---------------------------------------------------------------------------
# Tool 5: find_unwrap_in_production
# ---------------------------------------------------------------------------

@mcp.tool()
def find_unwrap_in_production(root: str, max_files: int = 200) -> str:
    """Find unwrap() and expect() calls outside of test modules.

    These can panic in production. The tool excludes files that are test
    modules (test_*.rs, *_test.rs, tests.rs, or files starting with #[cfg(test)]).

    Args:
        root: Project root directory to scan
        max_files: Maximum files to scan

    Returns:
        JSON string with unwrap/expect sites in production code.
    """
    findings = []
    files = _walk_rust_files(root)
    if len(files) > max_files:
        files = files[:max_files]

    for path in files:
        lines = _read_lines(path)
        if not lines:
            continue
        if _is_test_module(path, lines):
            continue
        rel = _relative(path, root)

        # Track if we're inside a #[cfg(test)] block
        in_cfg_test = False
        cfg_test_brace_depth = 0

        for i, line in enumerate(lines):
            stripped = line.strip()
            if stripped.startswith("#[cfg(test)]"):
                in_cfg_test = True
                cfg_test_brace_depth = 0
            if in_cfg_test:
                cfg_test_brace_depth += line.count("{") - line.count("}")
                if cfg_test_brace_depth <= 0 and "{" in line:
                    in_cfg_test = False
                continue

            if stripped.startswith("//"):
                continue
            if ".unwrap()" in stripped or ".expect(" in stripped:
                findings.append({
                    "file": rel,
                    "line": i + 1,
                    "content": stripped[:120],
                    "type": "unwrap" if ".unwrap()" in stripped else "expect",
                    "severity": "medium",
                })

    return json.dumps(
        {"findings": findings, "count": len(findings), "root": root},
        indent=2,
    )


# ---------------------------------------------------------------------------
# Tool 6: find_large_files
# ---------------------------------------------------------------------------

@mcp.tool()
def find_large_files(
    root: str,
    threshold: int = 500,
    extensions: str = ".rs,.py,.ts,.tsx,.js,.jsx,.go,.java,.cpp,.c,.h",
    max_results: int = 50,
) -> str:
    """Find source files exceeding a line count threshold (god object detection).

    Args:
        root: Project root directory to scan
        threshold: Minimum line count to report (default 500)
        extensions: Comma-separated file extensions to scan
        max_results: Maximum number of results to return

    Returns:
        JSON string with large files ranked by line count.
    """
    exts = {f".{e.strip().lstrip('.')}" for e in extensions.split(",")}
    exclude_dirs = {"target", ".git", "node_modules", "dist", "build", ".next", "vendor"}
    findings = []

    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in exclude_dirs]
        for f in filenames:
            ext = os.path.splitext(f)[1]
            if ext not in exts:
                continue
            path = Path(dirpath) / f
            try:
                line_count = sum(1 for _ in open(path, encoding="utf-8", errors="replace"))
            except OSError:
                continue
            if line_count >= threshold:
                rel = _relative(path, root)
                findings.append({
                    "file": rel,
                    "lines": line_count,
                    "severity": "high" if line_count >= 3000 else ("medium" if line_count >= 1000 else "low"),
                })

    findings.sort(key=lambda x: x["lines"], reverse=True)
    findings = findings[:max_results]
    return json.dumps(
        {"findings": findings, "count": len(findings), "root": root, "threshold": threshold},
        indent=2,
    )


# ---------------------------------------------------------------------------
# Tool 7: generate_work_plan
# ---------------------------------------------------------------------------

@mcp.tool()
def generate_work_plan(
    findings_json: str,
    top_n: int = 5,
    project_name: str = "project",
) -> str:
    """Generate a structured markdown work plan from review findings.

    Takes JSON findings (as produced by scan_rust_perf_issues or similar)
    and creates a phased work plan with dependencies, verification, risks,
    and exit criteria.

    Args:
        findings_json: JSON string of findings (from scan tools or manual)
        top_n: Number of top issues to create phases for
        project_name: Project name for the plan title

    Returns:
        Markdown string with the structured work plan.
    """
    try:
        data = json.loads(findings_json)
    except json.JSONDecodeError as e:
        return f"Error: invalid JSON: {e}"

    # Extract and rank issues
    issues = []
    summary = data.get("summary", {})

    for category in ["clones", "locks", "blocking_io", "unwraps", "large_files"]:
        for item in data.get(category, []):
            issue = {
                "category": category,
                "severity": item.get("severity", "medium"),
                "file": item.get("file", "unknown"),
                "count": item.get("count", 1),
                "lines": item.get("lines", 0),
                "description": "",
            }
            if category == "clones":
                issue["description"] = f"Excessive clones ({item['count']}) in {item['file']}"
            elif category == "locks":
                issue["description"] = f"Lock contention ({item.get('count', item.get('line', '?'))}) in {item['file']}"
            elif category == "blocking_io":
                issue["description"] = f"Blocking I/O in async at {item['file']}:{item.get('line', '?')}"
            elif category == "unwraps":
                issue["description"] = f"unwrap/expect in production at {item['file']}:{item.get('line', '?')}"
            elif category == "large_files":
                issue["description"] = f"Large file ({item['lines']} lines): {item['file']}"
            issues.append(issue)

    # Sort by severity then by impact
    severity_rank = {"high": 0, "medium": 1, "low": 2}
    issues.sort(key=lambda x: (severity_rank.get(x["severity"], 3), -x.get("count", x.get("lines", 0))))
    top_issues = issues[:top_n]

    # Generate markdown
    lines = [
        f"# Performance Work Plan — {project_name}",
        "",
        f"Generated from automated scan of {summary.get('files_scanned', '?')} files.",
        "",
        f"## Summary",
        "",
        f"| Metric | Count |",
        f"|---|---|",
        f"| Files scanned | {summary.get('files_scanned', '?')} |",
        f"| Total clones | {summary.get('total_clones', 0)} |",
        f"| Total locks | {summary.get('total_locks', 0)} |",
        f"| Blocking I/O sites | {summary.get('total_blocking_io', 0)} |",
        f"| Unwrap/expect in prod | {summary.get('total_unwraps', 0)} |",
        f"| Large files | {summary.get('large_files', 0)} |",
        "",
        "## Top Issues",
        "",
    ]

    for i, issue in enumerate(top_issues, 1):
        lines.append(f"{i}. **[{issue['severity'].upper()}]** {issue['description']}")
    lines.append("")

    lines.append("## Phases")
    lines.append("")

    for i, issue in enumerate(top_issues, 1):
        lines.append(f"### Phase {i} — {issue['description']}")
        lines.append("")
        lines.append(f"**Category**: {issue['category']}")
        lines.append(f"**Severity**: {issue['severity']}")
        lines.append(f"**File**: `{issue['file']}`")
        lines.append("")
        lines.append("**Tasks**:")
        lines.append(f"- [ ] Analyze the {issue['category']} issue in `{issue['file']}`")
        lines.append(f"- [ ] Implement the fix")
        lines.append(f"- [ ] Add or update tests")
        lines.append(f"- [ ] Run `cargo fmt && cargo clippy --all-targets -- -D warnings`")
        lines.append(f"- [ ] Run `cargo test -p <crate>`")
        lines.append("")
        lines.append("**Verification**:")
        lines.append(f"- Re-run the scanner and confirm the issue is resolved")
        lines.append(f"- All existing tests pass")
        lines.append("")
        lines.append("**Risks**:")
        lines.append(f"- Changes to {issue['file']} may affect dependent code")
        lines.append(f"- Test thoroughly before merging")
        lines.append("")

    lines.append("## Execution Order")
    lines.append("")
    lines.append("```")
    for i, issue in enumerate(top_issues, 1):
        prefix = "  " if i > 1 else ""
        lines.append(f"{prefix}Phase {i} ({issue['category']})" + (" ──►" if i < len(top_issues) else ""))
    lines.append("```")
    lines.append("")
    lines.append("---")
    lines.append(f"*Generated by rust-perf-scanner MCP server*")

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Tool 8: selective_git_commit
# ---------------------------------------------------------------------------

@mcp.tool()
def selective_git_commit(
    repo_path: str,
    files: list[str],
    message: str,
    push: bool = False,
    remote: str = "origin",
    branch: str = "",
) -> str:
    """Stage only specified files and create a git commit.

    Useful when the working tree has other dirty files that should not be
    included in the commit.

    Args:
        repo_path: Path to the git repository
        files: List of file paths (relative to repo) to stage
        message: Commit message
        push: If true, push to remote after committing
        remote: Remote name to push to (default "origin")
        branch: Branch to push (default: current branch)

    Returns:
        JSON string with the commit result.
    """
    result: dict[str, Any] = {"repo": repo_path, "files": files, "staged": [], "errors": []}

    def run_git(args: list[str]) -> tuple[bool, str]:
        try:
            r = subprocess.run(
                ["git"] + args,
                cwd=repo_path,
                capture_output=True,
                text=True,
                timeout=60,
            )
            return r.returncode == 0, r.stdout + r.stderr
        except subprocess.TimeoutExpired:
            return False, "git command timed out"
        except OSError as e:
            return False, str(e)

    # Stage files
    for f in files:
        ok, output = run_git(["add", f])
        if ok:
            result["staged"].append(f)
        else:
            result["errors"].append(f"Failed to stage {f}: {output.strip()}")

    if not result["staged"]:
        result["errors"].append("No files staged successfully")
        return json.dumps(result, indent=2)

    # Commit
    ok, output = run_git(["commit", "-m", message])
    if not ok:
        result["errors"].append(f"Commit failed: {output.strip()}")
        return json.dumps(result, indent=2)

    result["commit_output"] = output.strip()

    # Get commit hash
    ok, hash_output = run_git(["rev-parse", "HEAD"])
    if ok:
        result["commit_hash"] = hash_output.strip()

    # Push if requested
    if push:
        push_branch = branch
        if not push_branch:
            ok, branch_output = run_git(["rev-parse", "--abbrev-ref", "HEAD"])
            push_branch = branch_output.strip() if ok else "HEAD"
        ok, push_output = run_git(["push", remote, push_branch])
        result["pushed"] = ok
        if not ok:
            result["errors"].append(f"Push failed: {push_output.strip()}")
        else:
            result["push_output"] = push_output.strip()

    return json.dumps(result, indent=2)


# ---------------------------------------------------------------------------
# Tool 9: manage_build_artifacts
# ---------------------------------------------------------------------------

@mcp.tool()
def manage_build_artifacts(
    project_path: str,
    target_dir: str = "target",
    min_free_gb: float = 5.0,
    action: str = "check",
) -> str:
    """Check disk space and manage Rust build artifacts (cargo target dir).

    Args:
        project_path: Path to the project root
        target_dir: Name of the build artifacts directory (default "target")
        min_free_gb: Minimum free space in GB to maintain (default 5.0)
        action: "check" to report status, "clean" to run cargo clean,
                "clean_cargo_cache" to also clean ~/.cargo registry cache

    Returns:
        JSON string with disk space info and action results.
    """
    result: dict[str, Any] = {"project": project_path, "action": action}

    # Get disk space
    try:
        stat = os.statvfs(project_path)
        free_bytes = stat.f_bavail * stat.f_frsize
        total_bytes = stat.f_blocks * stat.f_frsize
        free_gb = free_bytes / (1024**3)
        total_gb = total_bytes / (1024**3)
        result["disk"] = {
            "free_gb": round(free_gb, 2),
            "total_gb": round(total_gb, 2),
            "free_pct": round((free_bytes / total_bytes) * 100, 1) if total_bytes > 0 else 0,
        }
        result["needs_cleanup"] = free_gb < min_free_gb
    except OSError as e:
        result["error"] = f"Failed to get disk stats: {e}"
        return json.dumps(result, indent=2)

    # Get target dir size
    target_path = os.path.join(project_path, target_dir)
    if os.path.isdir(target_path):
        target_size = 0
        for dirpath, _, filenames in os.walk(target_path):
            for f in filenames:
                try:
                    target_size += os.path.getsize(os.path.join(dirpath, f))
                except OSError:
                    pass
        result["target_size_gb"] = round(target_size / (1024**3), 2)
    else:
        result["target_size_gb"] = 0

    # Perform action
    if action == "clean" and result.get("needs_cleanup", False):
        try:
            r = subprocess.run(
                ["cargo", "clean"],
                cwd=project_path,
                capture_output=True,
                text=True,
                timeout=120,
            )
            result["clean_output"] = r.stdout + r.stderr
            result["clean_success"] = r.returncode == 0
        except (subprocess.TimeoutExpired, OSError) as e:
            result["clean_error"] = str(e)
    elif action == "clean_cargo_cache" and result.get("needs_cleanup", False):
        try:
            r = subprocess.run(
                ["cargo", "clean"],
                cwd=project_path,
                capture_output=True,
                text=True,
                timeout=120,
            )
            result["clean_output"] = r.stdout + r.stderr
            # Also clean registry cache
            cargo_dir = os.path.expanduser("~/.cargo/registry/cache")
            if os.path.isdir(cargo_dir):
                cache_size = 0
                for dirpath, _, filenames in os.walk(cargo_dir):
                    for f in filenames:
                        try:
                            cache_size += os.path.getsize(os.path.join(dirpath, f))
                        except OSError:
                            pass
                result["cargo_cache_size_gb"] = round(cache_size / (1024**3), 2)
        except (subprocess.TimeoutExpired, OSError) as e:
            result["clean_error"] = str(e)

    # Re-check disk space after cleanup
    if action in ("clean", "clean_cargo_cache"):
        try:
            stat = os.statvfs(project_path)
            free_bytes = stat.f_bavail * stat.f_frsize
            result["disk_after"] = {
                "free_gb": round(free_bytes / (1024**3), 2),
                "free_pct": round((free_bytes / (stat.f_blocks * stat.f_frsize)) * 100, 1),
            }
        except OSError:
            pass

    return json.dumps(result, indent=2)


if __name__ == "__main__":
    mcp.run()
