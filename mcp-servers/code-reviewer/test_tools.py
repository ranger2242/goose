"""Test harness for code-reviewer MCP server tools."""
import asyncio
import sys
import json

sys.path.insert(0, ".")
import server


async def call_tool(name: str, args: dict) -> str:
    result = await server.mcp.call_tool(name, args)
    if isinstance(result, tuple):
        for item in result[0]:
            if hasattr(item, "text"):
                return item.text
    return str(result)


async def run_all_tests():
    results = {}

    # 1. scan_blocking_io_in_async
    print("=" * 70)
    print("TEST 1: scan_blocking_io_in_async")
    print("=" * 70)
    r = await call_tool("scan_blocking_io_in_async", {
        "path": "/home/ranger2242/goose/crates/goose/src/agents/platform_extensions"
    })
    print(r)
    results["blocking_io"] = r
    print()

    # 2. find_unwrap_in_production
    print("=" * 70)
    print("TEST 2: find_unwrap_in_production")
    print("=" * 70)
    r = await call_tool("find_unwrap_in_production", {
        "path": "/home/ranger2242/goose/crates/goose-providers/src"
    })
    print(r[:2000])
    results["unwrap"] = r
    print()

    # 3. find_on2_patterns
    print("=" * 70)
    print("TEST 3: find_on2_patterns")
    print("=" * 70)
    r = await call_tool("find_on2_patterns", {
        "path": "/home/ranger2242/goose/crates/goose-context-management/src"
    })
    print(r)
    results["on2"] = r
    print()

    # 4. find_lock_contention
    print("=" * 70)
    print("TEST 4: find_lock_contention")
    print("=" * 70)
    r = await call_tool("find_lock_contention", {
        "path": "/home/ranger2242/goose/crates/goose-providers/src"
    })
    print(r[:2000])
    results["lock"] = r
    print()

    # 5. scan_react_antipatterns
    print("=" * 70)
    print("TEST 5: scan_react_antipatterns")
    print("=" * 70)
    r = await call_tool("scan_react_antipatterns", {
        "path": "/home/ranger2242/goose/ui/desktop/src/contexts"
    })
    print(r)
    results["react"] = r
    print()

    # 6. cargo_changed_crates (fmt --check only - safe, no compilation)
    print("=" * 70)
    print("TEST 6: cargo_changed_crates (fmt --check)")
    print("=" * 70)
    r = await call_tool("cargo_changed_crates", {
        "action": "fmt --check",
        "base_ref": "HEAD~1",
        "project_path": "/home/ranger2242/goose"
    })
    print(r[:1000])
    results["cargo"] = r
    print()

    # 7. Edge cases
    print("=" * 70)
    print("TEST 7: Edge cases")
    print("=" * 70)

    # Empty/non-existent path
    r = await call_tool("scan_blocking_io_in_async", {"path": "/nonexistent/path"})
    print(f"Non-existent path: {r}")
    results["edge_nonexistent"] = r

    # Single file
    r = await call_tool("find_unwrap_in_production", {"path": "/home/ranger2242/goose/crates/goose/src/agents/agent.rs"})
    print(f"Single file unwrap (first 200 chars): {r[:200]}")
    results["edge_single_file"] = r

    # Path with no Rust files
    r = await call_tool("scan_blocking_io_in_async", {"path": "/home/ranger2242/goose/ui/desktop/src"})
    print(f"Non-Rust dir for blocking scan: {r}")
    results["edge_no_rust"] = r

    print()
    return results


if __name__ == "__main__":
    asyncio.run(run_all_tests())
