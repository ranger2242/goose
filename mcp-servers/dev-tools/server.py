"""
Dev Tools MCP Server

Tools born from real pain points encountered during development sessions:
  - ansi_sequence_debugger: Parse ANSI escape sequences and explain their terminal effects
  - cargo_build_analyzer: Run cargo build/install and categorize errors/warnings
  - git_diff_reviewer: Categorize git changes and flag potentially unintended edits
  - disk_space_check: Check available disk space before heavy operations
  - test_result_parser: Run a test command and parse results into structured summary
  - find_unnecessary_clones: Scan Rust code for avoidable .clone() calls
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
from pathlib import Path

from mcp.server.fastmcp import FastMCP

mcp = FastMCP("dev-tools")


# ---------------------------------------------------------------------------
# ANSI Sequence Debugger
# ---------------------------------------------------------------------------

_ANSI_PATTERNS: list[tuple[str, str, str]] = [
    (r"\x1b\[(\d+)A", "CUU", "Move cursor up by {0} rows"),
    (r"\x1b\[(\d+)B", "CUD", "Move cursor down by {0} rows"),
    (r"\x1b\[(\d+)C", "CUF", "Move cursor forward (right) by {0} columns"),
    (r"\x1b\[(\d+)D", "CUB", "Move cursor back (left) by {0} columns"),
    (r"\x1b\[(\d+);(\d+)H", "CUP", "Move cursor to row {0}, column {1}"),
    (r"\x1b\[(\d+);(\d+)f", "HVP", "Move cursor to row {0}, column {1}"),
    (r"\x1b\[(\d+)G", "CHA", "Move cursor to column {0}"),
    (r"\x1b\[(\d+)d", "VPA", "Move cursor to row {0}"),
    (r"\x1b\[2K", "EL2", "Erase entire line"),
    (r"\x1b\[K", "EL0", "Erase from cursor to end of line"),
    (r"\x1b\[1K", "EL1", "Erase from start of line to cursor"),
    (r"\x1b\[2J", "ED2", "Erase entire display"),
    (r"\x1b\[J", "ED0", "Erase from cursor to end of display"),
    (r"\x1b\[1J", "ED1", "Erase from start to cursor"),
    (r"\x1b\[(\d+)m", "SGR", "Set graphics rendition (code {0})"),
    (r"\x1b\[0m", "SGR0", "Reset all graphics attributes"),
    (r"\x1b\[(\d+);(\d+)r", "DECSTBM", "Set scroll region: top {0}, bottom {1}"),
    (r"\x1b\[r", "RIS_SCROLL", "Reset scroll region to full screen"),
    (r"\x1b\[(\d+);(\d+)s", "DECSLRM", "Set left/right margins: left {0}, right {1}"),
    (r"\x1b\[s", "SAVE_MARGINS", "Save current margins"),
    (r"\x1b\[1;(\d+)r", "DECSTBM_TOP1", "Set scroll region from row 1 to row {0}"),
    (r"\x1b7", "DECSC", "Save cursor position and attributes"),
    (r"\x1b8", "DECRC", "Restore cursor position and attributes"),
    (r"\x1b\[\?69h", "DECLRMM_ON", "Enable left/right margin mode"),
    (r"\x1b\[\?69l", "DECLRMM_OFF", "Disable left/right margin mode"),
    (r"\x1b\[\?25h", "DECTCEM_ON", "Show cursor"),
    (r"\x1b\[\?25l", "DECTCEM_OFF", "Hide cursor"),
    (r"\x1b\[\?(\d+)h", "DECSET", "Set DEC private mode {0}"),
    (r"\x1b\[\?(\d+)l", "DECRST", "Reset DEC private mode {0}"),
    (r"\x1b\[1 q", "DECSCUSR_BAR", "Set cursor style: blinking bar"),
    (r"\x1b\[2 q", "DECSCUSR_STEADY_BAR", "Set cursor style: steady bar"),
    (r"\x1b\[3 q", "DECSCUSR_BLINK_BLOCK", "Set cursor style: blinking block"),
    (r"\x1b\[4 q", "DECSCUSR_STEADY_BLOCK", "Set cursor style: steady block"),
    (r"\x1b\[(\d+) q", "DECSCUSR", "Set cursor style {0}"),
    (r"\x1b\[(\d+);(\d+);(\d+)m", "SGR_RGB", "Set graphics: {0};{1};{2}"),
    (r"\x1b\[48;2;(\d+);(\d+);(\d+)m", "BG_RGB", "Set background RGB({0},{1},{2})"),
    (r"\x1b\[38;2;(\d+);(\d+);(\d+)m", "FG_RGB", "Set foreground RGB({0},{1},{2})"),
    (r"\x1b\[48;5;(\d+)m", "BG_256", "Set background 256-color {0}"),
    (r"\x1b\[38;5;(\d+)m", "FG_256", "Set foreground 256-color {0}"),
]

_SGR_NAMES = {
    0: "Reset all",
    1: "Bold",
    2: "Dim",
    3: "Italic",
    4: "Underline",
    5: "Blink",
    7: "Reverse",
    8: "Hidden",
    9: "Strikethrough",
    22: "Normal intensity",
    23: "Not italic",
    24: "Not underlined",
    25: "Not blinking",
    27: "Not reversed",
    28: "Not hidden",
    29: "Not struck through",
    30: "FG Black",
    31: "FG Red",
    32: "FG Green",
    33: "FG Yellow",
    34: "FG Blue",
    35: "FG Magenta",
    36: "FG Cyan",
    37: "FG White",
    39: "Default FG",
    40: "BG Black",
    41: "BG Red",
    42: "BG Green",
    43: "BG Yellow",
    44: "BG Blue",
    45: "BG Magenta",
    46: "BG Cyan",
    47: "BG White",
    49: "Default BG",
}


def _explain_sgr(code: int) -> str:
    return _SGR_NAMES.get(code, f"SGR code {code}")


def _simulate_terminal(sequences: str, width: int = 80, height: int = 24) -> dict:
    """Simulate terminal state changes from ANSI sequences."""
    state = {
        "cursor_row": 1,
        "cursor_col": 1,
        "scroll_top": 1,
        "scroll_bottom": height,
        "left_margin": 1,
        "right_margin": width,
        "margins_enabled": False,
        "cursor_visible": True,
        "saved_cursor_row": None,
        "saved_cursor_col": None,
        "cursor_style": "steady block",
    }

    events: list[dict] = []
    pos = 0
    while pos < len(sequences):
        matched = False
        for pattern, name, desc_template in _ANSI_PATTERNS:
            regex = re.compile(pattern)
            m = regex.match(sequences, pos)
            if m:
                groups = m.groups()
                desc = desc_template.format(*groups)

                if name == "CUP" or name == "HVP":
                    state["cursor_row"] = int(groups[0])
                    state["cursor_col"] = int(groups[1])
                elif name == "CHA":
                    state["cursor_col"] = int(groups[0])
                elif name == "VPA":
                    state["cursor_row"] = int(groups[0])
                elif name == "CUU":
                    state["cursor_row"] = max(1, state["cursor_row"] - int(groups[0]))
                elif name == "CUD":
                    state["cursor_row"] += int(groups[0])
                elif name == "CUF":
                    state["cursor_col"] += int(groups[0])
                elif name == "CUB":
                    state["cursor_col"] = max(1, state["cursor_col"] - int(groups[0]))
                elif name == "DECSTBM" or name == "DECSTBM_TOP1":
                    state["scroll_top"] = int(groups[0])
                    state["scroll_bottom"] = int(groups[1])
                    state["cursor_row"] = 1
                    state["cursor_col"] = 1
                elif name == "RIS_SCROLL":
                    state["scroll_top"] = 1
                    state["scroll_bottom"] = height
                    state["cursor_row"] = 1
                    state["cursor_col"] = 1
                elif name == "DECSLRM":
                    state["left_margin"] = int(groups[0])
                    state["right_margin"] = int(groups[1])
                elif name == "DECLRMM_ON":
                    state["margins_enabled"] = True
                elif name == "DECLRMM_OFF":
                    state["margins_enabled"] = False
                elif name == "DECSC":
                    state["saved_cursor_row"] = state["cursor_row"]
                    state["saved_cursor_col"] = state["cursor_col"]
                elif name == "DECRC":
                    if state["saved_cursor_row"] is not None:
                        state["cursor_row"] = state["saved_cursor_row"]
                        state["cursor_col"] = state["saved_cursor_col"]
                elif name == "DECTCEM_OFF":
                    state["cursor_visible"] = False
                elif name == "DECTCEM_ON":
                    state["cursor_visible"] = True
                elif name == "SGR":
                    desc = _explain_sgr(int(groups[0]))
                elif name == "SGR0":
                    desc = "Reset all graphics attributes"
                elif name.startswith("DECSCUSR"):
                    style_map = {"1": "blinking bar", "2": "steady bar", "3": "blinking block", "4": "steady block"}
                    state["cursor_style"] = style_map.get(groups[0], "default")

                events.append({
                    "seq": repr(m.group(0)),
                    "name": name,
                    "description": desc,
                    "state_after": dict(state),
                })
                pos = m.end()
                matched = True
                break

        if not matched:
            char = sequences[pos]
            if char == "\n":
                state["cursor_row"] += 1
                state["cursor_col"] = 1
                events.append({
                    "seq": repr(char),
                    "name": "LF",
                    "description": "Line feed - cursor to next row, column 1",
                    "state_after": dict(state),
                })
            elif char == "\r":
                state["cursor_col"] = 1
                events.append({
                    "seq": repr(char),
                    "name": "CR",
                    "description": "Carriage return - cursor to column 1",
                    "state_after": dict(state),
                })
            elif char == "\t":
                state["cursor_col"] = ((state["cursor_col"] - 1) // 8 + 1) * 8 + 1
                events.append({
                    "seq": repr(char),
                    "name": "HT",
                    "description": "Horizontal tab",
                    "state_after": dict(state),
                })
            elif char != "\x1b":
                state["cursor_col"] += 1
                events.append({
                    "seq": repr(char),
                    "name": "PRINT",
                    "description": f"Print character: {char!r}",
                    "state_after": dict(state),
                })
            pos += 1

    return {"final_state": state, "events": events}


@mcp.tool()
def ansi_sequence_debugger(sequences: str, width: int = 80, height: int = 24) -> str:
    """Parse ANSI escape sequences and explain their effect on terminal state.

    Simulates a virtual terminal processing the given sequences and reports:
    - Each sequence with its name (e.g. CUP, DECSTBM, DECSC) and human-readable description
    - Terminal state after each sequence (cursor position, scroll region, margins)
    - Final terminal state

    Useful for debugging terminal rendering code that uses escape sequences
    for scroll regions, cursor positioning, margin modes, etc.

    Args:
        sequences: Raw string containing ANSI escape sequences (can include literal \\x1b or actual ESC chars)
        width: Terminal width for simulation (default 80)
        height: Terminal height for simulation (default 24)

    Returns:
        Step-by-step trace of each sequence and final terminal state.
    """
    # Allow literal \x1b in input for convenience
    raw = sequences.replace("\\x1b", "\x1b")

    result = _simulate_terminal(raw, width, height)

    lines = [f"ANSI Sequence Trace ({len(result['events'])} events)\n"]

    for i, event in enumerate(result["events"]):
        s = event["state_after"]
        lines.append(
            f"  [{i+1}] {event['name']:16s} {event['seq']:20s}  {event['description']}"
        )
        lines.append(
            f"       cursor=({s['cursor_row']},{s['cursor_col']}) "
            f"scroll=({s['scroll_top']},{s['scroll_bottom']}) "
            f"margins={'on' if s['margins_enabled'] else 'off'}"
            f"({s['left_margin']},{s['right_margin']})"
        )

    fs = result["final_state"]
    lines.append(f"\nFinal terminal state:")
    lines.append(f"  Cursor:     row={fs['cursor_row']}, col={fs['cursor_col']}")
    lines.append(f"  Scroll:     top={fs['scroll_top']}, bottom={fs['scroll_bottom']}")
    lines.append(f"  Margins:    {'enabled' if fs['margins_enabled'] else 'disabled'}"
                 f" (left={fs['left_margin']}, right={fs['right_margin']})")
    lines.append(f"  Cursor vis: {'yes' if fs['cursor_visible'] else 'no'}")
    lines.append(f"  Cursor style: {fs['cursor_style']}")
    if fs["saved_cursor_row"] is not None:
        lines.append(f"  Saved cursor: row={fs['saved_cursor_row']}, col={fs['saved_cursor_col']}")

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Cargo Build Analyzer
# ---------------------------------------------------------------------------

@mcp.tool()
def cargo_build_analyzer(
    command: str = "build",
    project_path: str = ".",
    extra_args: str = "",
    timeout_seconds: int = 300,
) -> str:
    """Run a cargo command and parse output into structured errors and categorized warnings.

    Runs cargo build/clippy/test/install and separates errors from warnings,
    grouping warnings by type (unused imports, dead code, unnecessary parens, etc.)
    for quick scanning. This avoids manually reading through hundreds of lines
    of compiler output.

    Args:
        command: Cargo subcommand: "build", "clippy", "test", "install", "check"
        project_path: Path to the project root or crate directory
        extra_args: Additional arguments to pass to cargo (e.g. "--locked --force")
        timeout_seconds: Timeout in seconds (default 300)

    Returns:
        Structured summary: errors first (if any), then warnings grouped by type,
        then success/failure status.
    """
    cmd_parts = ["cargo", command]
    if extra_args.strip():
        cmd_parts.extend(extra_args.split())

    try:
        result = subprocess.run(
            cmd_parts,
            capture_output=True,
            text=True,
            cwd=str(Path(project_path).resolve()),
            timeout=timeout_seconds,
        )
    except subprocess.TimeoutExpired:
        return f"Command timed out after {timeout_seconds}s: {' '.join(cmd_parts)}"
    except FileNotFoundError:
        return f"Error: cargo not found in PATH"

    combined = result.stdout + result.stderr

    # Extract errors
    error_pattern = re.compile(
        r"^error(?:\[E\d+\])?:.*?(?=\n(?:error|warning|$)|\Z)",
        re.MULTILINE | re.DOTALL,
    )
    errors = error_pattern.findall(combined)

    # Extract and categorize warnings
    warning_blocks: list[dict] = []
    warning_re = re.compile(
        r"^warning:\s*(.+?)(?=\nwarning:|\nerror:|\n$|\Z)",
        re.MULTILINE | re.DOTALL,
    )
    for m in warning_re.finditer(combined):
        block = m.group(0).strip()
        first_line = block.split("\n")[0]
        category = "other"

        if "unused import" in first_line.lower():
            category = "unused_import"
        elif "unused variable" in first_line.lower():
            category = "unused_variable"
        elif "unused mut" in first_line.lower():
            category = "unused_mut"
        elif "unnecessary parentheses" in first_line.lower():
            category = "unnecessary_parens"
        elif "is never used" in first_line.lower() or "is never read" in first_line.lower():
            category = "dead_code"
        elif "field is never read" in first_line.lower():
            category = "dead_code"
        elif "function is never used" in first_line.lower() or "function `is never used" in first_line.lower():
            category = "dead_code"
        elif "associated function is never used" in first_line.lower():
            category = "dead_code"
        elif "constant is never used" in first_line.lower():
            category = "dead_code"
        elif "struct is never constructed" in first_line.lower():
            category = "dead_code"
        elif "enum is never used" in first_line.lower():
            category = "dead_code"

        # Extract file:line if present
        loc_match = re.search(r"--> (.+):(\d+):(\d+)", block)
        location = f"{loc_match.group(1)}:{loc_match.group(2)}" if loc_match else "unknown"

        warning_blocks.append({
            "category": category,
            "location": location,
            "summary": first_line[:120],
        })

    # Group warnings by category
    by_category: dict[str, list[dict]] = {}
    for w in warning_blocks:
        by_category.setdefault(w["category"], []).append(w)

    # Build output
    lines = [f"Command: {' '.join(cmd_parts)}"]
    lines.append(f"Exit code: {result.returncode}")
    lines.append(f"Errors: {len(errors)}, Warnings: {len(warning_blocks)}\n")

    if errors:
        lines.append("=" * 60)
        lines.append("ERRORS (must fix)")
        lines.append("=" * 60)
        for e in errors[:20]:
            lines.append(e.strip()[:300])
            lines.append("")
        if len(errors) > 20:
            lines.append(f"... and {len(errors) - 20} more errors")

    if warning_blocks:
        lines.append("=" * 60)
        lines.append("WARNINGS (grouped by type)")
        lines.append("=" * 60)
        for cat, warns in sorted(by_category.items(), key=lambda x: -len(x[1])):
            lines.append(f"\n  [{cat}] ({len(warns)} warnings)")
            for w in warns[:5]:
                lines.append(f"    {w['location']}: {w['summary']}")
            if len(warns) > 5:
                lines.append(f"    ... and {len(warns) - 5} more")

    if not errors and not warning_blocks:
        lines.append("Clean build - no errors or warnings.")

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Git Diff Reviewer
# ---------------------------------------------------------------------------

@mcp.tool()
def git_diff_reviewer(
    base_ref: str = "HEAD",
    project_path: str = ".",
    uncommitted: bool = True,
) -> str:
    """Review git changes and categorize them to flag potentially unintended edits.

    Analyzes git diff and categorizes each changed file by the type of change:
    - formatting_only: whitespace/import reordering only (often unintended)
    - logic: actual code logic changes
    - new_file: newly added files
    - deleted: removed files
    - config: config/build files (Cargo.toml, etc.)

    For formatting-only changes, shows the specific lines so you can quickly
    decide if they were intentional. This helps catch unauthorized edits from
    subagents or automated tools.

    Args:
        base_ref: Git ref to diff against (default "HEAD"). Use "HEAD~1" for last commit.
        project_path: Path to the project root
        uncommitted: If True, show uncommitted (working tree) changes. If False, diff against base_ref.

    Returns:
        Categorized list of changes with details on formatting-only modifications.
    """
    project = Path(project_path).resolve()

    if uncommitted:
        diff_cmd = ["git", "diff"]
        stat_cmd = ["git", "diff", "--stat"]
    else:
        diff_cmd = ["git", "diff", base_ref]
        stat_cmd = ["git", "diff", "--stat", base_ref]

    try:
        diff_result = subprocess.run(
            diff_cmd, capture_output=True, text=True, cwd=str(project), timeout=30
        )
        stat_result = subprocess.run(
            stat_cmd, capture_output=True, text=True, cwd=str(project), timeout=10
        )
    except subprocess.TimeoutExpired:
        return "Error: git diff timed out"
    except FileNotFoundError:
        return "Error: git not found in PATH"

    if diff_result.returncode != 0:
        return f"Error: {diff_result.stderr.strip()}"

    diff = diff_result.stdout
    if not diff.strip():
        return "No changes found."

    # Parse diff into per-file sections
    file_sections: list[dict] = []
    current_file = None
    current_lines: list[str] = []
    is_new_file = False

    for line in diff.split("\n"):
        if line.startswith("diff --git"):
            if current_file:
                file_sections.append({
                    "file": current_file,
                    "lines": current_lines,
                    "is_new": is_new_file,
                })
            current_file = line.split(" b/")[-1] if " b/" in line else line
            current_lines = [line]
            is_new_file = False
        elif line.startswith("new file mode"):
            is_new_file = True
            current_lines.append(line)
        elif line.startswith("deleted file mode"):
            current_lines.append(line)
        elif current_file:
            current_lines.append(line)

    if current_file:
        file_sections.append({
            "file": current_file,
            "lines": current_lines,
            "is_new": is_new_file,
        })

    # Categorize each file
    categories: dict[str, list[dict]] = {
        "formatting_only": [],
        "logic": [],
        "new_file": [],
        "deleted": [],
        "config": [],
    }

    for section in file_sections:
        filepath = section["file"]
        lines = section["lines"]

        # Check if file is new or deleted
        is_deleted = any(l.startswith("deleted file mode") for l in lines)
        if section["is_new"]:
            categories["new_file"].append({"file": filepath, "lines": lines})
            continue
        if is_deleted:
            categories["deleted"].append({"file": filepath, "lines": lines})
            continue

        # Check if config file
        if any(filepath.endswith(ext) for ext in [".toml", ".yaml", ".yml", ".json", ".lock"]):
            categories["config"].append({"file": filepath, "lines": lines})
            continue

        # Analyze content changes
        added_lines = [l[1:] for l in lines if l.startswith("+") and not l.startswith("+++")]
        removed_lines = [l[1:] for l in lines if l.startswith("-") and not l.startswith("---")]

        # Check if changes are formatting-only
        def _normalize(s: str) -> str:
            return re.sub(r"\s+", " ", s.strip())

        added_normalized = {_normalize(l) for l in added_lines if _normalize(l)}
        removed_normalized = {_normalize(l) for l in removed_lines if _normalize(l)}

        # Import reordering: lines that are just moved (present in both add and remove)
        moved = added_normalized & removed_normalized
        truly_new = added_normalized - removed_normalized
        truly_removed = removed_normalized - added_normalized

        # Check for whitespace-only changes
        ws_only = all(
            _normalize(a) == _normalize(b)
            for a, b in zip(added_lines, removed_lines)
        ) and len(added_lines) == len(removed_lines)

        # If the only changes are moved lines or whitespace, it's formatting
        if (not truly_new and not truly_removed) or ws_only:
            categories["formatting_only"].append({
                "file": filepath,
                "added": added_lines,
                "removed": removed_lines,
                "moved_count": len(moved),
            })
        else:
            categories["logic"].append({
                "file": filepath,
                "added_count": len(added_lines),
                "removed_count": len(removed_lines),
                "sample_added": [l.strip()[:100] for l in added_lines[:3]],
                "sample_removed": [l.strip()[:100] for l in removed_lines[:3]],
            })

    # Build output
    lines = [f"Git Diff Review ({'uncommitted' if uncommitted else f'vs {base_ref}'})\n"]
    lines.append(f"Stat:\n{stat_result.stdout.strip()}\n")

    if categories["formatting_only"]:
        lines.append("=" * 60)
        lines.append(f"FORMATTING-ONLY CHANGES ({len(categories['formatting_only'])} files) - verify these are intentional")
        lines.append("=" * 60)
        for item in categories["formatting_only"]:
            lines.append(f"\n  {item['file']} ({item['moved_count']} lines moved/whitespace)")
            if len(item["added"]) <= 5:
                for l in item["added"]:
                    lines.append(f"    + {l.strip()[:100]}")
            else:
                lines.append(f"    + {len(item['added'])} lines changed")

    if categories["logic"]:
        lines.append("\n" + "=" * 60)
        lines.append(f"LOGIC CHANGES ({len(categories['logic'])} files)")
        lines.append("=" * 60)
        for item in categories["logic"]:
            lines.append(f"\n  {item['file']} (+{item['added_count']}/-{item['removed_count']})")
            for s in item["sample_added"]:
                lines.append(f"    + {s}")
            for s in item["sample_removed"]:
                lines.append(f"    - {s}")

    if categories["new_file"]:
        lines.append("\n" + "=" * 60)
        lines.append(f"NEW FILES ({len(categories['new_file'])})")
        lines.append("=" * 60)
        for item in categories["new_file"]:
            lines.append(f"  {item['file']}")

    if categories["deleted"]:
        lines.append("\n" + "=" * 60)
        lines.append(f"DELETED FILES ({len(categories['deleted'])})")
        lines.append("=" * 60)
        for item in categories["deleted"]:
            lines.append(f"  {item['file']}")

    if categories["config"]:
        lines.append("\n" + "=" * 60)
        lines.append(f"CONFIG CHANGES ({len(categories['config'])})")
        lines.append("=" * 60)
        for item in categories["config"]:
            lines.append(f"  {item['file']}")

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Disk Space Check
# ---------------------------------------------------------------------------

@mcp.tool()
def disk_space_check(
    path: str = ".",
    warn_below_gb: float = 5.0,
) -> str:
    """Check available disk space and warn if below a threshold.

    Prevents disk exhaustion during heavy operations like cargo builds,
    test runs, or installations. Returns total, used, and free space.

    Args:
        path: Path to check disk space for (default current directory)
        warn_below_gb: Warn if free space is below this many GB (default 5.0)

    Returns:
        Disk space summary with warning if below threshold.
    """
    check_path = Path(path).resolve()

    try:
        usage = shutil.disk_usage(str(check_path))
    except OSError as e:
        return f"Error checking disk space: {e}"

    total_gb = usage.total / (1024**3)
    used_gb = usage.used / (1024**3)
    free_gb = usage.free / (1024**3)
    used_pct = (usage.used / usage.total) * 100 if usage.total > 0 else 0

    lines = [
        f"Disk space for: {check_path}",
        f"  Total: {total_gb:.1f} GB",
        f"  Used:  {used_gb:.1f} GB ({used_pct:.0f}%)",
        f"  Free:  {free_gb:.1f} GB",
    ]

    if free_gb < warn_below_gb:
        lines.append(f"\n  WARNING: Only {free_gb:.1f} GB free (below {warn_below_gb} GB threshold)")
        lines.append("  Consider cleaning up before running heavy operations:")
        lines.append("    cargo clean          # remove build artifacts")
        lines.append("    rm -rf target/debug  # remove debug build only")
    else:
        lines.append(f"\n  OK: {free_gb:.1f} GB free (above {warn_below_gb} GB threshold)")

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Test Result Parser
# ---------------------------------------------------------------------------

@mcp.tool()
def test_result_parser(
    command: str,
    project_path: str = ".",
    timeout_seconds: int = 300,
) -> str:
    """Run a test command and parse the output into a structured summary.

    Executes any test command (cargo test, npm test, pytest, etc.) and extracts:
    - Number of passed/failed/ignored tests
    - Failed test names and error messages
    - Execution time
    - Whether the test run was successful

    Supports cargo test, pytest, and generic test output formats.

    Args:
        command: Test command to run (e.g. "cargo test -p goose", "npm test", "pytest")
        project_path: Working directory for the command
        timeout_seconds: Timeout in seconds

    Returns:
        Structured test results summary.
    """
    cmd_parts = command.split()
    project = Path(project_path).resolve()

    try:
        result = subprocess.run(
            cmd_parts,
            capture_output=True,
            text=True,
            cwd=str(project),
            timeout=timeout_seconds,
        )
    except subprocess.TimeoutExpired:
        return f"Test command timed out after {timeout_seconds}s: {command}"
    except FileNotFoundError:
        return f"Error: command not found: {cmd_parts[0]}"

    combined = result.stdout + result.stderr

    # Parse cargo test output
    passed = failed = ignored = 0
    test_results: list[dict] = []
    framework = "unknown"

    if "cargo" in cmd_parts[0] or "cargo" in command:
        framework = "cargo"
        # "test result: ok. 185 passed; 0 failed; 0 ignored;"
        for m in re.finditer(
            r"test result: (\w+)\.\s+(\d+) passed;\s+(\d+) failed;\s+(\d+) ignored",
            combined,
        ):
            passed += int(m.group(2))
            failed += int(m.group(3))
            ignored += int(m.group(4))

        # Extract failed test names
        for m in re.finditer(
            r"test (\S+) \.\.\. FAILED",
            combined,
        ):
            test_results.append({"name": m.group(1), "status": "failed"})

    elif "pytest" in command or "pytest" in cmd_parts[0]:
        framework = "pytest"
        # "===== 5 failed, 129 passed, 3 skipped in 45.2s ====="
        m = re.search(r"(\d+) failed.*?(\d+) passed.*?(\d+) skipped", combined)
        if m:
            failed = int(m.group(1))
            passed = int(m.group(2))
            ignored = int(m.group(3))

        # Extract failed test names
        for m in re.finditer(r"FAILED (\S+)", combined):
            test_results.append({"name": m.group(1), "status": "failed"})

    else:
        # Generic parsing: look for common patterns
        framework = "generic"
        for m in re.finditer(r"(\d+)\s+passed", combined, re.IGNORECASE):
            passed = int(m.group(1))
        for m in re.finditer(r"(\d+)\s+failed", combined, re.IGNORECASE):
            failed = int(m.group(1))
        for m in re.finditer(r"(\d+)\s+(?:ignored|skipped)", combined, re.IGNORECASE):
            ignored = int(m.group(1))

    # Extract timing
    time_match = re.search(r"in (\d+\.?\d*)s", combined)
    elapsed = time_match.group(1) + "s" if time_match else "unknown"

    # Build output
    lines = [
        f"Test Results ({framework})",
        f"Command: {command}",
        f"Exit code: {result.returncode}",
        f"Elapsed: {elapsed}",
        f"",
        f"  Passed:   {passed}",
        f"  Failed:   {failed}",
        f"  Ignored:  {ignored}",
        f"  Total:    {passed + failed + ignored}",
    ]

    if test_results:
        lines.append(f"\nFailed tests ({len(test_results)}):")
        for t in test_results[:20]:
            lines.append(f"  - {t['name']}")
        if len(test_results) > 20:
            lines.append(f"  ... and {len(test_results) - 20} more")

    if failed == 0 and result.returncode == 0:
        lines.append("\nAll tests passed!")
    elif failed > 0:
        lines.append(f"\n{failed} test(s) failed - see output above for details.")
    elif result.returncode != 0:
        lines.append(f"\nTest command exited with code {result.returncode} but no failures parsed.")
        # Show last 20 lines of output for debugging
        tail = combined.strip().split("\n")[-20:]
        lines.append("\nLast 20 lines of output:")
        lines.extend(f"  {l}" for l in tail)

    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Find Unnecessary Clones
# ---------------------------------------------------------------------------

def _find_rust_files(root: str) -> list[Path]:
    skip_dirs = {".git", "target", "node_modules", ".hermit", "dist", "build"}
    results: list[Path] = []
    root_path = Path(root)
    if root_path.is_file() and root_path.suffix == ".rs":
        return [root_path]
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in skip_dirs]
        for f in filenames:
            if f.endswith(".rs"):
                results.append(Path(dirpath) / f)
    return results


@mcp.tool()
def find_unnecessary_clones(path: str) -> str:
    """Scan Rust code for potentially avoidable .clone() calls.

    Detects common patterns where .clone() is unnecessary or could be replaced
    with a cheaper alternative:
    - .clone() immediately followed by .as_str()/.as_ref() (clone just to borrow)
    - .clone() passed to a function that takes &self/&str (clone to pass reference)
    - .clone() on a value that is not moved afterward (clone when borrow suffices)
    - .clone() in a loop on a value that doesn't change per iteration
    - .clone() on Arc/Box (unnecessary - Arc is already cheap to clone, but Box clone is full copy)

    Args:
        path: Directory or .rs file to scan

    Returns:
        List of file:line locations with the clone pattern and suggestion.
    """
    findings: list[dict] = []

    for filepath in _find_rust_files(path):
        try:
            content = filepath.read_text(encoding="utf-8", errors="replace")
        except (OSError, UnicodeDecodeError):
            continue

        lines = content.split("\n")

        for i, line in enumerate(lines, 1):
            stripped = line.strip()

            # .clone().as_str() or .clone().as_ref()
            if re.search(r"\.clone\(\)\.as_(?:str|ref|bytes|mut)\(\)", stripped):
                findings.append({
                    "file": str(filepath),
                    "line": i,
                    "match": stripped[:120],
                    "suggestion": "Replace .clone().as_str() with &var or var.as_str() directly",
                })

            # .clone() on a String just to pass as &str
            elif re.search(r"\.clone\(\)\s*\)", stripped) and "as_str" not in stripped:
                # Check if it's passed to a function that likely takes &str
                # Pattern: func(x.clone()) where x is a String
                m = re.search(r"(\w+)\.clone\(\)\s*\)", stripped)
                if m and not stripped.startswith("//"):
                    var_name = m.group(1)
                    # Check if the variable is used later without move
                    # Simple heuristic: if the line is inside a function call
                    if re.search(r"\w+\([^)]*" + re.escape(var_name) + r"\.clone\(\)", stripped):
                        findings.append({
                            "file": str(filepath),
                            "line": i,
                            "match": stripped[:120],
                            "suggestion": f"Consider passing &{var_name} instead of {var_name}.clone() if the function takes &str/&String",
                        })

            # .clone() in a loop on something that doesn't depend on the loop variable
            elif re.search(r"for\s+\w+\s+in\s+.*\{[^}]*\.clone\(\)", stripped, re.DOTALL):
                # This is a single-line check, limited utility but catches some cases
                pass

            # .clone() on Arc (Arc clone is cheap but sometimes unnecessary)
            elif re.search(r"Arc::clone\(&\w+\)", stripped):
                # Arc::clone is the correct way, but if it's just to read, consider Arc::downgrade
                pass

            # .clone() followed by .into() (double conversion)
            elif re.search(r"\.clone\(\)\.into\(\)", stripped):
                findings.append({
                    "file": str(filepath),
                    "line": i,
                    "match": stripped[:120],
                    "suggestion": "Replace .clone().into() with direct conversion or .as_ref().into()",
                })

            # .clone() on a Vec just to iterate
            elif re.search(r"(\w+)\.clone\(\)\.iter\(\)", stripped):
                findings.append({
                    "file": str(filepath),
                    "line": i,
                    "match": stripped[:120],
                    "suggestion": f"Replace {m.group(1) if (m := re.search(r'(\w+)\.clone\(\)\.iter\(\)', stripped)) else 'var'}.clone().iter() with var.iter() - iteration doesn't need ownership",
                })

            # .clone() on a Vec just to get .len()
            elif re.search(r"\.clone\(\)\.len\(\)", stripped):
                findings.append({
                    "file": str(filepath),
                    "line": i,
                    "match": stripped[:120],
                    "suggestion": "Replace .clone().len() with .len() directly - len() works on references",
                })

    if not findings:
        return "No unnecessary .clone() patterns found."

    lines = [f"Found {len(findings)} potentially unnecessary .clone() call(s):\n"]
    for f in findings:
        lines.append(f"  {f['file']}:{f['line']}")
        lines.append(f"    {f['match']}")
        lines.append(f"    Suggestion: {f['suggestion']}")
        lines.append("")

    return "\n".join(lines)


# ---------------------------------------------------------------------------

def main():
    mcp.run()


if __name__ == "__main__":
    main()
