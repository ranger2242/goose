//! Comprehensive edge-case test suite for the developer platform extension.
//!
//! Covers all 10 base tools: read, read_multiple, write, edit, scratchpad_write,
//! scratchpad_read, shell, tree, read_image, ask_user_question.
//!
//! Tests go through `DeveloperClient::call_tool` for end-to-end dispatch coverage
//! (argument parsing, working_dir propagation, tool dispatch) and also call
//! individual tool functions directly for unit-level edge cases.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::object;
use tokio_util::sync::CancellationToken;

use goose::agents::mcp_client::McpClientTrait;
use goose::agents::platform_extensions::developer::{
    edit::{EditTools, FileReadParams},
    image::{CropParams, ImageReadParams, ImageTool},
    shell::{ShellParams, ShellTool},
    tree::{TreeParams, TreeTool},
    DeveloperClient,
};
use goose::agents::platform_extensions::PlatformExtensionContext;
use goose::agents::ToolCallContext;
use goose::session::SessionManager;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn test_context(data_dir: PathBuf) -> PlatformExtensionContext {
    PlatformExtensionContext {
        extension_manager: None,
        session_manager: Arc::new(SessionManager::new(data_dir)),
        scheduler: None,
        session: None,
        use_login_shell_path: false,
    }
}

fn make_client() -> (DeveloperClient, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let client = DeveloperClient::new(test_context(dir.path().join("sessions"))).unwrap();
    (client, dir)
}

fn ctx(wd: Option<PathBuf>) -> ToolCallContext {
    ToolCallContext::new("test-session".to_owned(), wd, None)
}

fn ctx_session(sid: &str, wd: Option<PathBuf>) -> ToolCallContext {
    ToolCallContext::new(sid.to_owned(), wd, None)
}

fn text(result: &CallToolResult) -> &str {
    match &result.content[0] {
        ContentBlock::Text(t) => &t.text,
        _ => panic!("expected text content, got {:?}", result.content[0]),
    }
}

fn all_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_err(result: &CallToolResult) -> bool {
    result.is_error.unwrap_or(false)
}

fn is_ok(result: &CallToolResult) -> bool {
    !is_err(result)
}

fn write_file(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, content).unwrap();
    path
}

fn write_bytes(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, bytes).unwrap();
    path
}

/// Minimal valid 2x2 red PNG (73 bytes).
const MINIMAL_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0xFD, 0xD4, 0x9A,
    0x73, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x44, 0x0C, 0x10, 0x0A, 0x00, 0x1F, 0xEE, 0x03, 0xFD, 0x8B, 0x5F, 0x14, 0xD4, 0x00, 0x00, 0x00,
    0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn write_png(dir: &Path, name: &str) -> PathBuf {
    write_bytes(dir, name, MINIMAL_PNG)
}
// ---------------------------------------------------------------------------
// READ TOOL
// ---------------------------------------------------------------------------

mod read_tool {
    use super::*;

    #[tokio::test]
    async fn read_existing_file_absolute() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "test.txt", "hello world");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "hello world");
    }

    #[tokio::test]
    async fn read_relative_with_working_dir() {
        let (client, dir) = make_client();
        write_file(dir.path(), "rel.txt", "relative content");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "read",
                Some(object!({ "path": "rel.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "relative content");
    }

    #[tokio::test]
    async fn read_nonexistent_file() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": "/nonexistent/path/file.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to read"));
    }

    #[tokio::test]
    async fn read_directory_not_file() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": dir.path().to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to read"));
    }

    #[tokio::test]
    async fn read_empty_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "empty.txt", "");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "");
    }

    #[tokio::test]
    async fn read_with_line_param() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "lines.txt", "line1\nline2\nline3\nline4");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "line": 3 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "line3\nline4");
    }

    #[tokio::test]
    async fn read_with_limit_param() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "lines.txt", "line1\nline2\nline3\nline4");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "limit": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "line1\nline2\n");
    }

    #[tokio::test]
    async fn read_with_line_and_limit() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "lines.txt", "l1\nl2\nl3\nl4\nl5\nl6");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(
                    object!({ "path": path.to_string_lossy().to_string(), "line": 2, "limit": 3 }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "l2\nl3\nl4\n");
    }

    #[tokio::test]
    async fn read_line_beyond_eof() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "short.txt", "only line");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "line": 99 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "");
    }

    #[tokio::test]
    async fn read_line_1_returns_full() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "a\nb\nc");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "line": 1 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "a\nb\nc");
    }

    #[tokio::test]
    async fn read_limit_zero_returns_empty() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "a\nb\nc");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "limit": 0 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "");
    }

    #[tokio::test]
    async fn read_limit_larger_than_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "a\nb");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "limit": 999 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "a\nb");
    }

    #[tokio::test]
    async fn read_non_utf8_file() {
        let (client, dir) = make_client();
        let path = write_bytes(
            dir.path(),
            "binary.bin",
            &[0xFF, 0xFE, 0x00, 0x01, 0xC0, 0xC1],
        );
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to read"));
    }

    #[tokio::test]
    async fn read_file_with_trailing_newline() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "content\n");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "content\n");
    }

    #[tokio::test]
    async fn read_file_without_trailing_newline() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "content");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "content");
    }

    #[tokio::test]
    async fn read_file_with_crlf_endings() {
        let (client, dir) = make_client();
        let path = write_bytes(dir.path(), "crlf.txt", b"a\r\nb\r\nc");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "a\r\nb\r\nc");
    }

    #[tokio::test]
    async fn read_with_dotdot_traversal() {
        let (client, dir) = make_client();
        write_file(dir.path(), "target.txt", "found");
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().join("sub"))),
                "read",
                Some(object!({ "path": "../target.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "found");
    }

    #[tokio::test]
    async fn read_unicode_content() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "uni.txt", "héllo wörld 日本語 🎉");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "héllo wörld 日本語 🎉");
    }

    #[tokio::test]
    async fn read_file_with_only_newlines() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "nl.txt", "\n\n\n");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "\n\n\n");
    }

    #[tokio::test]
    async fn read_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "read", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn read_missing_path_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "line": 1 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn read_with_extra_unknown_fields() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "content");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "bogus": 42 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "content");
    }

    #[tokio::test]
    async fn read_path_as_non_string_type() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": 12345 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn read_omitting_optional_line_and_limit() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "a\nb\nc");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "a\nb\nc");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn read_via_symlink() {
        let (client, dir) = make_client();
        let target = write_file(dir.path(), "real.txt", "symlink target");
        let link = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": link.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "symlink target");
    }

    #[tokio::test]
    async fn read_line_zero_treated_as_line_one() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "a\nb\nc");
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string(), "line": 0 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "a\nb\nc");
    }

    #[test]
    fn read_direct_function_with_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "f.txt", "direct");
        let tools = EditTools::new();
        let r = tools.file_read_with_cwd(
            FileReadParams {
                path: "f.txt".to_string(),
                line: None,
                limit: None,
            },
            Some(dir.path()),
        );
        assert!(is_ok(&r));
        assert_eq!(text(&r), "direct");
    }

    #[test]
    fn read_direct_function_absolute_path_no_working_dir() {
        let dir = tempfile::tempdir().unwrap();
        let abs = write_file(dir.path(), "abs.txt", "absolute");
        let tools = EditTools::new();
        let r = tools.file_read_with_cwd(
            FileReadParams {
                path: abs.to_string_lossy().to_string(),
                line: None,
                limit: None,
            },
            None,
        );
        assert!(is_ok(&r));
        assert_eq!(text(&r), "absolute");
    }
}

// ---------------------------------------------------------------------------
// READ_MULTIPLE TOOL
// ---------------------------------------------------------------------------

mod read_multiple_tool {
    use super::*;

    #[tokio::test]
    async fn read_multiple_all_existing() {
        let (client, dir) = make_client();
        let p1 = write_file(dir.path(), "a.txt", "content_a");
        let p2 = write_file(dir.path(), "b.txt", "content_b");
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p1.to_string_lossy().to_string(), p2.to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("content_a"));
        assert!(t.contains("content_b"));
        assert!(t.contains("Read 2 file(s)"));
    }

    #[tokio::test]
    async fn read_multiple_one_missing() {
        let (client, dir) = make_client();
        let p1 = write_file(dir.path(), "exists.txt", "ok");
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p1.to_string_lossy().to_string(), dir.path().join("missing.txt").to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("ok"));
        assert!(t.contains("ERROR"));
        assert!(t.contains("skipped 1"));
    }

    #[tokio::test]
    async fn read_multiple_all_missing() {
        let (client, dir) = make_client();
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [dir.path().join("no1.txt").to_string_lossy().to_string(), dir.path().join("no2.txt").to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("skipped 2"));
        assert!(t.contains("Read 0 file(s)"));
    }

    #[tokio::test]
    async fn read_multiple_empty_list() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(object!({ "paths": [] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("Read 0 file(s)"));
        assert!(t.contains("skipped 0"));
    }

    #[tokio::test]
    async fn read_multiple_headers_only() {
        let (client, dir) = make_client();
        let p1 = write_file(dir.path(), "a.txt", "line1\nline2\nline3");
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(
                    object!({ "paths": [p1.to_string_lossy().to_string()], "headers_only": true }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("3 lines"));
        assert!(!t.contains("line1"));
    }

    #[tokio::test]
    async fn read_multiple_with_max_lines_per_file() {
        let (client, dir) = make_client();
        let p = write_file(dir.path(), "big.txt", "l1\nl2\nl3\nl4\nl5");
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p.to_string_lossy().to_string()], "max_lines_per_file": 2 })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("2 of 5 lines"));
        assert!(t.contains("l1"));
        assert!(!t.contains("l3"));
    }

    #[tokio::test]
    async fn read_multiple_max_lines_per_file_zero() {
        let (client, dir) = make_client();
        let p = write_file(dir.path(), "f.txt", "l1\nl2\nl3");
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p.to_string_lossy().to_string()], "max_lines_per_file": 0 })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("0 of 3 lines"));
    }

    #[tokio::test]
    async fn read_multiple_exceeding_total_output_limit() {
        let (client, dir) = make_client();
        let big = "x".repeat(40_000);
        let p1 = write_file(dir.path(), "big1.txt", &big);
        let p2 = write_file(dir.path(), "big2.txt", &big);
        let p3 = write_file(dir.path(), "big3.txt", &big);
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p1.to_string_lossy().to_string(), p2.to_string_lossy().to_string(), p3.to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("truncated"));
    }

    #[tokio::test]
    async fn read_multiple_duplicate_paths() {
        let (client, dir) = make_client();
        let p = write_file(dir.path(), "dup.txt", "content");
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p.to_string_lossy().to_string(), p.to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Read 2 file(s)"));
    }

    #[tokio::test]
    async fn read_multiple_relative_paths_with_working_dir() {
        let (client, dir) = make_client();
        write_file(dir.path(), "rel1.txt", "r1");
        write_file(dir.path(), "rel2.txt", "r2");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "read_multiple",
                Some(object!({ "paths": ["rel1.txt", "rel2.txt"] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("r1"));
        assert!(t.contains("r2"));
    }

    #[tokio::test]
    async fn read_multiple_non_utf8_file() {
        let (client, dir) = make_client();
        let p1 = write_file(dir.path(), "ok.txt", "ok");
        let p2 = write_bytes(dir.path(), "bad.bin", &[0xFF, 0xFE, 0x00]);
        let r = client.call_tool(&ctx(None), "read_multiple",
            Some(object!({ "paths": [p1.to_string_lossy().to_string(), p2.to_string_lossy().to_string()] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("ok"));
        assert!(t.contains("ERROR"));
        assert!(t.contains("skipped 1"));
    }

    #[tokio::test]
    async fn read_multiple_directory_path() {
        let (client, dir) = make_client();
        let subdir = dir.path().join("subdir");
        fs::create_dir_all(&subdir).unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(object!({ "paths": [subdir.to_string_lossy().to_string()] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("ERROR"));
        assert!(t.contains("skipped 1"));
    }

    #[tokio::test]
    async fn read_multiple_single_file() {
        let (client, dir) = make_client();
        let p = write_file(dir.path(), "only.txt", "only content");
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(object!({ "paths": [p.to_string_lossy().to_string()] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("only content"));
        assert!(text(&r).contains("Read 1 file(s)"));
    }

    #[tokio::test]
    async fn read_multiple_missing_paths_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(object!({ "headers_only": true })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn read_multiple_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "read_multiple", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn read_multiple_omitting_optional_fields() {
        let (client, dir) = make_client();
        let p = write_file(dir.path(), "f.txt", "content");
        let r = client
            .call_tool(
                &ctx(None),
                "read_multiple",
                Some(object!({ "paths": [p.to_string_lossy().to_string()] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("content"));
    }
}

// ---------------------------------------------------------------------------
// WRITE TOOL
// ---------------------------------------------------------------------------

mod write_tool {
    use super::*;

    #[tokio::test]
    async fn write_new_file_absolute() {
        let (client, dir) = make_client();
        let path = dir.path().join("new.txt");
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": path.to_string_lossy().to_string(), "content": "hello" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Created"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "hello");
    }

    #[tokio::test]
    async fn write_new_file_relative_with_working_dir() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "write",
                Some(object!({ "path": "rel.txt", "content": "relative" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(
            fs::read_to_string(dir.path().join("rel.txt")).unwrap(),
            "relative"
        );
    }

    #[tokio::test]
    async fn write_creates_nested_dirs() {
        let (client, dir) = make_client();
        let path = dir.path().join("a/b/c/deep.txt");
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": path.to_string_lossy().to_string(), "content": "nested" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "nested");
    }

    #[tokio::test]
    async fn write_overwrite_existing() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "existing.txt", "old content");
        let r = client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "new content" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Wrote"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "new content");
    }

    #[tokio::test]
    async fn write_empty_content() {
        let (client, dir) = make_client();
        let path = dir.path().join("empty.txt");
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": path.to_string_lossy().to_string(), "content": "" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[tokio::test]
    async fn write_no_trailing_newline() {
        let (client, dir) = make_client();
        let path = dir.path().join("nonl.txt");
        let r = client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "line1\nline2" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "line1\nline2");
    }

    #[tokio::test]
    async fn write_unicode_content() {
        let (client, dir) = make_client();
        let path = dir.path().join("uni.txt");
        let r = client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "héllo 日本語 🎉" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "héllo 日本語 🎉");
    }

    #[tokio::test]
    async fn write_to_directory_path_fails() {
        let (client, dir) = make_client();
        let subdir = dir.path().join("subdir");
        fs::create_dir_all(&subdir).unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": subdir.to_string_lossy().to_string(), "content": "test" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to write"));
    }

    #[tokio::test]
    async fn write_missing_path_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "content": "test" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn write_missing_content_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": "/tmp/test.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn write_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "write", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn write_overwrite_destroys_old_content() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "long original content here");
        client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": path.to_string_lossy().to_string(), "content": "short" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "short");
    }

    #[tokio::test]
    async fn write_deeply_nested_dirs() {
        let (client, dir) = make_client();
        let path = dir.path().join("a/b/c/d/e/f/g.txt");
        let r = client
            .call_tool(
                &ctx(None),
                "write",
                Some(object!({ "path": path.to_string_lossy().to_string(), "content": "deep" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "deep");
    }

    #[tokio::test]
    async fn write_content_with_null_bytes() {
        let (client, dir) = make_client();
        let path = dir.path().join("nulls.txt");
        let r = client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "before\u{0000}after" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read(&path).unwrap(), b"before\x00after");
    }
}

// ---------------------------------------------------------------------------
// EDIT TOOL
// ---------------------------------------------------------------------------

mod edit_tool {
    use super::*;

    #[tokio::test]
    async fn edit_unique_match() {
        let (client, dir) = make_client();
        let path = write_file(
            dir.path(),
            "f.txt",
            "fn foo() {\n    println!(\"hello\");\n}",
        );
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "println!(\"hello\");", "after": "println!(\"world\");" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("world"));
        assert!(!content.contains("hello"));
    }

    #[tokio::test]
    async fn edit_no_match_returns_error_with_preview() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "some content");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "nonexistent", "after": "replacement" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        let t = text(&r);
        assert!(t.contains("No match found"));
        assert!(t.contains("File preview"));
    }

    #[tokio::test]
    async fn edit_multiple_matches_returns_error() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "foo\nbar\nfoo\nbaz");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "foo", "after": "qux" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Found 2 matches"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "foo\nbar\nfoo\nbaz");
    }

    #[tokio::test]
    async fn edit_delete_with_empty_after() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "keep\ndelete me\nkeep");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "\ndelete me", "after": "" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep\nkeep");
    }

    #[tokio::test]
    async fn edit_before_equals_after_no_change() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "unchanged content");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "unchanged", "after": "unchanged" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "unchanged content");
    }

    #[tokio::test]
    async fn edit_nonexistent_file() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "edit",
                Some(object!({ "path": "/nonexistent/file.txt", "before": "a", "after": "b" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to read"));
    }

    #[tokio::test]
    async fn edit_multiline_before_after() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "line1\nline2\nline3\nline4");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "line2\nline3", "after": "replaced2\nreplaced3\nreplaced3b" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("replaced2"));
        assert!(!content.contains("line2"));
    }

    #[tokio::test]
    async fn edit_whitespace_sensitive() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "    indented code");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "indented code", "after": "matched" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "    matched");
    }

    #[tokio::test]
    async fn edit_whitespace_mismatch() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "    indented");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "indented", "after": "replaced" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "    replaced");
    }

    #[tokio::test]
    async fn edit_relative_path_with_working_dir() {
        let (client, dir) = make_client();
        write_file(dir.path(), "rel.txt", "before");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "edit",
                Some(object!({ "path": "rel.txt", "before": "before", "after": "after" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(
            fs::read_to_string(dir.path().join("rel.txt")).unwrap(),
            "after"
        );
    }

    #[tokio::test]
    async fn edit_missing_path_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "edit",
                Some(object!({ "before": "a", "after": "b" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn edit_missing_before_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "edit",
                Some(object!({ "path": "/tmp/f.txt", "after": "b" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn edit_missing_after_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "edit",
                Some(object!({ "path": "/tmp/f.txt", "before": "a" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn edit_before_with_special_regex_chars_is_literal() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "price is $100 (each)");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "$100 (each)", "after": "$200 (each)" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(fs::read_to_string(&path).unwrap().contains("$200 (each)"));
    }

    #[tokio::test]
    async fn edit_before_spans_entire_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "entire file content");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "entire file content", "after": "replaced entirely" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "replaced entirely");
    }

    #[tokio::test]
    async fn edit_before_at_start_of_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "start\nmiddle\nend");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "start", "after": "beginning" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "beginning\nmiddle\nend");
    }

    #[tokio::test]
    async fn edit_before_at_end_of_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "start\nmiddle\nend");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "end", "after": "finish" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&path).unwrap(), "start\nmiddle\nfinish");
    }

    #[tokio::test]
    async fn edit_empty_before_multiple_matches_error() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "f.txt", "hello");
        let r = client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "", "after": "x" })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("matches"));
    }

    #[tokio::test]
    async fn edit_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "edit", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }
}

// ---------------------------------------------------------------------------
// STRING_REPLACE UNIT TESTS
// ---------------------------------------------------------------------------

mod string_replace_unit {
    use super::*;

    #[test]
    fn string_replace_no_match_error_has_suggestion() {
        let content = "function hello() {\n    return 'world';\n}";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content,
            "nonexistent",
            "replacement",
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("No match found"));
    }

    #[test]
    fn string_replace_multiple_matches_error_lists_locations() {
        let content = "foo\nbar\nfoo\nbaz";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content, "foo", "qux",
        );
        assert!(result.is_err());
        let msg = result.unwrap_err();
        assert!(msg.contains("Found 2 matches"));
        assert!(msg.contains("line 1"));
        assert!(msg.contains("line 3"));
    }

    #[test]
    fn string_replace_empty_after_deletes() {
        let content = "keep\ndelete me\nkeep";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content,
            "\ndelete me",
            "",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "keep\nkeep");
    }

    #[test]
    fn string_replace_before_equals_after_no_change() {
        let content = "unchanged content";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content,
            "unchanged",
            "unchanged",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "unchanged content");
    }

    #[test]
    fn string_replace_unicode_content() {
        let content = "héllo wörld";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content, "héllo", "goodbye",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "goodbye wörld");
    }

    #[test]
    fn string_replace_multiline_before() {
        let content = "line1\nline2\nline3\nline4";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content,
            "line2\nline3",
            "replaced",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "line1\nreplaced\nline4");
    }

    #[test]
    fn string_replace_special_regex_chars_are_literal() {
        let content = "price is $100 (each) [2]";
        let result = goose::agents::platform_extensions::developer::edit::string_replace(
            content,
            "$100 (each) [2]",
            "$200",
        );
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "price is $200");
    }

    #[test]
    fn string_replace_many_matches_truncates_list() {
        let content = "a ".repeat(10);
        let result =
            goose::agents::platform_extensions::developer::edit::string_replace(&content, "a", "b");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("more"));
    }
}

// ---------------------------------------------------------------------------
// SCRATCHPAD_WRITE TOOL
// ---------------------------------------------------------------------------

mod scratchpad_write_tool {
    use super::*;

    #[tokio::test]
    async fn scratchpad_write_new_note() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_write",
                Some(object!({ "key": "findings", "content": "found 3 issues" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("saved"));
        assert!(dir.path().join(".goose/scratchpad/findings.md").exists());
    }

    #[tokio::test]
    async fn scratchpad_write_append_to_nonexistent_creates() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_write",
                Some(object!({ "key": "new", "content": "first", "append": true })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(
            fs::read_to_string(dir.path().join(".goose/scratchpad/new.md")).unwrap(),
            "first"
        );
    }

    #[tokio::test]
    async fn scratchpad_write_append_to_existing() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "todo", "content": "Fix LCD" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let r = client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "todo", "content": "Fix EEPROM", "append": true })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let content = fs::read_to_string(dir.path().join(".goose/scratchpad/todo.md")).unwrap();
        assert!(content.contains("Fix LCD"));
        assert!(content.contains("Fix EEPROM"));
    }

    #[tokio::test]
    async fn scratchpad_write_overwrite_existing() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "k", "content": "original" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "k", "content": "replaced" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".goose/scratchpad/k.md")).unwrap(),
            "replaced"
        );
    }

    #[tokio::test]
    async fn scratchpad_write_special_chars_in_key_sanitized() {
        let (client, dir) = make_client();
        client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_write",
                Some(object!({ "key": "my/key with spaces", "content": "data" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(dir
            .path()
            .join(".goose/scratchpad/my_key_with_spaces.md")
            .exists());
    }

    #[tokio::test]
    async fn scratchpad_write_empty_content() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_write",
                Some(object!({ "key": "empty", "content": "" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(
            fs::read_to_string(dir.path().join(".goose/scratchpad/empty.md")).unwrap(),
            ""
        );
    }

    #[tokio::test]
    async fn scratchpad_write_key_collision_after_sanitization() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "foo/bar", "content": "first" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "foo_bar", "content": "second" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".goose/scratchpad/foo_bar.md")).unwrap(),
            "second"
        );
    }

    #[tokio::test]
    async fn scratchpad_write_missing_key_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "scratchpad_write",
                Some(object!({ "content": "data" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn scratchpad_write_missing_content_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "scratchpad_write",
                Some(object!({ "key": "k" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn scratchpad_write_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "scratchpad_write",
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn scratchpad_write_omitting_append_defaults_to_false() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "k", "content": "first" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "k", "content": "second" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".goose/scratchpad/k.md")).unwrap(),
            "second"
        );
    }
}

// ---------------------------------------------------------------------------
// SCRATCHPAD_READ TOOL
// ---------------------------------------------------------------------------

mod scratchpad_read_tool {
    use super::*;

    #[tokio::test]
    async fn scratchpad_read_existing_note() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "findings", "content": "found issues" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let r = client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_read",
                Some(object!({ "key": "findings" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("found issues"));
        assert!(t.contains("scratchpad/findings"));
    }

    #[tokio::test]
    async fn scratchpad_read_nonexistent_note() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_read",
                Some(object!({ "key": "nonexistent" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("No scratchpad notes found"));
    }

    #[tokio::test]
    async fn scratchpad_read_no_key_lists_all() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "findings", "content": "issue 1" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "todo", "content": "task 1" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let r = client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_read",
                Some(object!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("findings"));
        assert!(t.contains("todo"));
    }

    #[tokio::test]
    async fn scratchpad_read_no_notes_found() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_read",
                Some(object!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("No scratchpad notes found"));
    }

    #[tokio::test]
    async fn scratchpad_read_different_working_dir_not_found() {
        let (client, dir) = make_client();
        let wd1 = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd1.clone())),
                "scratchpad_write",
                Some(object!({ "key": "k", "content": "data" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let other_dir = tempfile::tempdir().unwrap();
        let r = client
            .call_tool(
                &ctx(Some(other_dir.path().to_path_buf())),
                "scratchpad_read",
                Some(object!({ "key": "k" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("No scratchpad notes found"));
    }

    #[tokio::test]
    async fn scratchpad_read_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "scratchpad_read",
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn scratchpad_read_empty_key_list_mode() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "scratchpad_read",
                Some(object!({ "key": null })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("No scratchpad notes found"));
    }
}

// ---------------------------------------------------------------------------
// SHELL TOOL
// ---------------------------------------------------------------------------

mod shell_tool {
    use super::*;
    use std::time::Duration;

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_simple_echo() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo hello" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("hello"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_stderr_captured() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo err >&2" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("err"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_nonzero_exit_is_error() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "exit 7" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Command exited with code 7"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_with_working_dir() {
        let (client, dir) = make_client();
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "shell",
                Some(object!({ "command": "pwd" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let observed = fs::canonicalize(text(&r).trim()).unwrap();
        let expected = fs::canonicalize(dir.path()).unwrap();
        assert_eq!(observed, expected);
    }

    #[tokio::test]
    async fn shell_empty_command_error() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Command cannot be empty"));
    }

    #[tokio::test]
    async fn shell_whitespace_only_command_error() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "   " })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Command cannot be empty"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_timeout_kills_command() {
        let (client, _dir) = make_client();
        let start = std::time::Instant::now();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "sleep 30", "timeout_secs": 1 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(start.elapsed().as_secs() < 10);
        assert!(is_err(&r));
        assert!(text(&r).contains("Command timed out after 1 seconds"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_timeout_does_not_trigger() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo fast", "timeout_secs": 10 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("fast"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_session_id_sets_env() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx_session("session-abc", None),
                "shell",
                Some(object!({ "command": "printenv AGENT_SESSION_ID" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r).trim(), "session-abc");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_no_output_message() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "true" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("(no output)"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_unicode_output() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo 'héllo wörld 日本語'" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("héllo wörld 日本語"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_cancellation_kills_process() {
        let (client, _dir) = make_client();
        let token = CancellationToken::new();
        let token_clone = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            token_clone.cancel();
        });
        let start = std::time::Instant::now();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "sleep 30" })),
                token,
            )
            .await
            .unwrap();
        assert!(start.elapsed().as_secs() < 5);
        assert!(is_err(&r));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_large_output_truncated() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "seq 1 3000" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = all_text(&r);
        assert!(t.contains("Full output saved to") || t.contains("truncated"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_multiline_command() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo line1\necho line2" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("line1"));
        assert!(t.contains("line2"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_command_with_pipes() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo 'a b c' | wc -w" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).trim().contains('3'));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_command_with_redirects() {
        let (client, dir) = make_client();
        let outfile = dir.path().join("out.txt");
        let r = client.call_tool(&ctx(Some(dir.path().to_path_buf())), "shell",
            Some(object!({ "command": format!("echo redirected > {}", outfile.to_string_lossy()) })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert_eq!(fs::read_to_string(&outfile).unwrap().trim(), "redirected");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_command_with_env_vars() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "MY_VAR=test123 && echo $MY_VAR" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("test123"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_nonexistent_command() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "this_command_does_not_exist_12345" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
    }

    #[tokio::test]
    async fn shell_missing_command_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "timeout_secs": 10 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn shell_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "shell", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_omitting_timeout_uses_default() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "echo no_timeout" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("no_timeout"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_stdout_stderr_separated_in_structured_content() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "shell",
                Some(object!({ "command": "printf 'out1\nout2\n'; printf 'err1\nerr2\n' >&2" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let structured = r.structured_content.expect("expected structured content");
        let stdout = structured
            .get("stdout")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let stderr = structured
            .get("stderr")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(stdout.contains("out1"));
        assert!(!stdout.contains("err"));
        assert!(stderr.contains("err1"));
        assert!(!stderr.contains("out"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_direct_function_with_working_dir() {
        let tool = ShellTool::new(false).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let r = tool
            .shell_with_cwd(
                ShellParams {
                    command: "pwd".to_string(),
                    timeout_secs: None,
                },
                Some(dir.path()),
                None,
                CancellationToken::new(),
            )
            .await;
        assert!(is_ok(&r));
        let observed = fs::canonicalize(text(&r).trim()).unwrap();
        let expected = fs::canonicalize(dir.path()).unwrap();
        assert_eq!(observed, expected);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_direct_function_exit_code_in_structured_content() {
        let tool = ShellTool::new(false).unwrap();
        let r = tool
            .shell(ShellParams {
                command: "exit 42".to_string(),
                timeout_secs: None,
            })
            .await;
        assert!(is_err(&r));
        let structured = r.structured_content.expect("expected structured content");
        assert_eq!(
            structured
                .get("exit_code")
                .and_then(|v| v.as_i64())
                .unwrap_or(0),
            42
        );
    }
}

// ---------------------------------------------------------------------------
// TREE TOOL
// ---------------------------------------------------------------------------

mod tree_tool {
    use super::*;

    #[tokio::test]
    async fn tree_lists_files_and_dirs() {
        let (client, dir) = make_client();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        write_file(dir.path(), "src/main.rs", "fn main() {}\n");
        write_file(dir.path(), "src/lib.rs", "pub fn lib() {}\n");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("src/"));
        assert!(t.contains("main.rs"));
        assert!(t.contains("lib.rs"));
    }

    #[tokio::test]
    async fn tree_depth_1_shows_only_top_level_subdirs() {
        let (client, dir) = make_client();
        fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        write_file(dir.path(), "a/b/c/deep.rs", "fn deep() {}\n");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 1 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("a/"));
        assert!(!t.contains("deep.rs"));
    }

    #[tokio::test]
    async fn tree_depth_0_unlimited() {
        let (client, dir) = make_client();
        fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        write_file(dir.path(), "a/b/c/deep.rs", "fn deep() {}\n");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 0 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("deep.rs"));
    }

    #[tokio::test]
    async fn tree_nonexistent_path_error() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": "/nonexistent/path", "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Path does not exist"));
    }

    #[tokio::test]
    async fn tree_file_not_dir_error() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "file.txt", "content");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": path.to_string_lossy().to_string(), "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("not a directory"));
    }

    #[tokio::test]
    async fn tree_respects_gitignore() {
        let (client, dir) = make_client();
        write_file(dir.path(), ".gitignore", "ignored/\n*.log\n");
        fs::create_dir_all(dir.path().join("ignored")).unwrap();
        write_file(dir.path(), "ignored/secret.rs", "fn secret() {}\n");
        write_file(dir.path(), "visible.rs", "fn visible() {}\n");
        write_file(dir.path(), "debug.log", "hidden\n");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("visible.rs"));
        assert!(!t.contains("ignored"));
        assert!(!t.contains("debug.log"));
    }

    #[tokio::test]
    async fn tree_empty_directory() {
        let (client, _dir) = make_client();
        let empty_dir = tempfile::tempdir().unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(
                    object!({ "path": empty_dir.path().to_string_lossy().to_string(), "depth": 2 }),
                ),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("(empty directory)"));
    }

    #[tokio::test]
    async fn tree_relative_path_with_working_dir() {
        let (client, dir) = make_client();
        let subdir = dir.path().join("project");
        fs::create_dir_all(&subdir).unwrap();
        write_file(&subdir, "main.rs", "fn main() {}\n");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "tree",
                Some(object!({ "path": "project", "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("main.rs"));
    }

    #[tokio::test]
    async fn tree_omitting_depth_defaults_to_2() {
        let (client, dir) = make_client();
        fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        write_file(dir.path(), "a/b/c/deep.rs", "fn deep() {}\n");
        write_file(dir.path(), "a/top.rs", "fn top() {}\n");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("a/"));
        assert!(t.contains("top.rs"));
        assert!(!t.contains("deep.rs"));
    }

    #[tokio::test]
    async fn tree_missing_path_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn tree_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "tree", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn tree_hidden_files_excluded() {
        let (client, dir) = make_client();
        write_file(dir.path(), ".hidden", "secret");
        write_file(dir.path(), "visible.txt", "ok");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("visible.txt"));
        assert!(!t.contains(".hidden"));
    }

    #[tokio::test]
    async fn tree_non_utf8_file_shows_zero_lines() {
        let (client, dir) = make_client();
        write_bytes(dir.path(), "bad.bin", &[0xFF, 0xFE, 0x00]);
        write_file(dir.path(), "good.txt", "line1\nline2");
        let r = client
            .call_tool(
                &ctx(None),
                "tree",
                Some(object!({ "path": dir.path().to_string_lossy().to_string(), "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let t = text(&r);
        assert!(t.contains("bad.bin"));
        assert!(t.contains("[0]"));
        assert!(t.contains("good.txt"));
        assert!(t.contains("[2]"));
    }

    #[test]
    fn tree_direct_function() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        write_file(dir.path(), "src/main.rs", "fn main() {}\n");
        let tool = TreeTool::new();
        let r = tool.tree(TreeParams {
            path: dir.path().to_string_lossy().to_string(),
            depth: 2,
        });
        assert!(is_ok(&r));
        assert!(text(&r).contains("src/"));
        assert!(text(&r).contains("main.rs"));
    }
}

// ---------------------------------------------------------------------------
// READ_IMAGE TOOL
// ---------------------------------------------------------------------------

mod read_image_tool {
    use super::*;

    #[tokio::test]
    async fn read_image_local_png() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "test.png");
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Loaded image"));
        assert!(text(&r).contains("image/png"));
        assert!(text(&r).contains("2x2"));
    }

    #[tokio::test]
    async fn read_image_nonexistent_file() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": "/nonexistent/image.png" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Error:"));
    }

    #[tokio::test]
    async fn read_image_non_image_file() {
        let (client, dir) = make_client();
        let path = write_file(dir.path(), "not_image.txt", "this is text, not an image");
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("unsupported image format"));
    }

    #[tokio::test]
    async fn read_image_with_valid_crop() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "crop.png");
        let r = client.call_tool(&ctx(None), "read_image",
            Some(object!({ "source": path.to_string_lossy().to_string(), "crop": { "x": 0, "y": 0, "width": 1, "height": 1 } })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Cropped from 2x2 to 1x1"));
    }

    #[tokio::test]
    async fn read_image_crop_out_of_bounds() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "crop_oob.png");
        let r = client.call_tool(&ctx(None), "read_image",
            Some(object!({ "source": path.to_string_lossy().to_string(), "crop": { "x": 0, "y": 0, "width": 3, "height": 3 } })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("exceeds image bounds"));
    }

    #[tokio::test]
    async fn read_image_crop_zero_width() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "crop_zw.png");
        let r = client.call_tool(&ctx(None), "read_image",
            Some(object!({ "source": path.to_string_lossy().to_string(), "crop": { "x": 0, "y": 0, "width": 0, "height": 1 } })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("must be greater than zero"));
    }

    #[tokio::test]
    async fn read_image_crop_zero_height() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "crop_zh.png");
        let r = client.call_tool(&ctx(None), "read_image",
            Some(object!({ "source": path.to_string_lossy().to_string(), "crop": { "x": 0, "y": 0, "width": 1, "height": 0 } })),
            CancellationToken::new()).await.unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("must be greater than zero"));
    }

    #[tokio::test]
    async fn read_image_crop_exact_bounds() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "crop_exact.png");
        let r = client.call_tool(&ctx(None), "read_image",
            Some(object!({ "source": path.to_string_lossy().to_string(), "crop": { "x": 0, "y": 0, "width": 2, "height": 2 } })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Cropped"));
    }

    #[tokio::test]
    async fn read_image_empty_source() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": "" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("source cannot be empty"));
    }

    #[tokio::test]
    async fn read_image_whitespace_source() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": "   " })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("source cannot be empty"));
    }

    #[tokio::test]
    async fn read_image_file_url() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "url.png");
        let url = format!("file://{}", path.to_string_lossy().to_string());
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": url })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Loaded image"));
    }

    #[tokio::test]
    async fn read_image_exceeding_size_limit() {
        let (client, dir) = make_client();
        let big_path = dir.path().join("huge.png");
        let mut big_file = fs::File::create(&big_path).unwrap();
        big_file.write_all(MINIMAL_PNG).unwrap();
        big_file.write_all(&vec![0u8; 21 * 1024 * 1024]).unwrap();
        drop(big_file);
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": big_path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("too large"));
    }

    #[tokio::test]
    async fn read_image_relative_path_with_working_dir() {
        let (client, dir) = make_client();
        write_png(dir.path(), "rel.png");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "read_image",
                Some(object!({ "source": "rel.png" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("Loaded image"));
    }

    #[tokio::test]
    async fn read_image_missing_source_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "crop": { "x": 0, "y": 0, "width": 1, "height": 1 } })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn read_image_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(&ctx(None), "read_image", None, CancellationToken::new())
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }

    #[tokio::test]
    async fn read_image_omitting_crop_defaults_to_none() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "nocrop.png");
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(!text(&r).contains("Cropped"));
    }

    #[tokio::test]
    async fn read_image_structured_content_has_dimensions() {
        let (client, dir) = make_client();
        let path = write_png(dir.path(), "struct.png");
        let r = client
            .call_tool(
                &ctx(None),
                "read_image",
                Some(object!({ "source": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        let structured = r.structured_content.expect("expected structured content");
        assert_eq!(structured.get("width").and_then(|v| v.as_u64()), Some(2));
        assert_eq!(structured.get("height").and_then(|v| v.as_u64()), Some(2));
        assert_eq!(
            structured.get("mimeType").and_then(|v| v.as_str()),
            Some("image/png")
        );
    }

    #[tokio::test]
    async fn read_image_direct_function() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_png(dir.path(), "direct.png");
        let tool = ImageTool::new();
        let r = tool
            .image_read_with_cwd(
                ImageReadParams {
                    source: path.to_string_lossy().to_string(),
                    crop: None,
                },
                None,
            )
            .await;
        assert!(is_ok(&r));
        assert!(text(&r).contains("Loaded image"));
    }

    #[tokio::test]
    async fn read_image_direct_function_with_crop() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_png(dir.path(), "direct_crop.png");
        let tool = ImageTool::new();
        let r = tool
            .image_read_with_cwd(
                ImageReadParams {
                    source: path.to_string_lossy().to_string(),
                    crop: Some(CropParams {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                    }),
                },
                None,
            )
            .await;
        assert!(is_ok(&r));
        assert!(text(&r).contains("Cropped"));
    }
}

// ---------------------------------------------------------------------------
// ASK_USER_QUESTION TOOL
// ---------------------------------------------------------------------------

mod ask_user_question_tool {
    use super::*;

    #[tokio::test]
    async fn ask_user_non_interactive_returns_no_response() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "ask_user_question",
                Some(object!({ "question": "Pick one", "options": ["a", "b", "c"] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("non-interactive") || text(&r).contains("no response"));
    }

    #[tokio::test]
    async fn ask_user_missing_question_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "ask_user_question",
                Some(object!({ "options": ["a", "b"] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn ask_user_missing_options_field() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "ask_user_question",
                Some(object!({ "question": "What?" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Failed to parse arguments"));
    }

    #[tokio::test]
    async fn ask_user_empty_options() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "ask_user_question",
                Some(object!({ "question": "Pick", "options": [] })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_options_as_objects_with_label() {
        let (client, _dir) = make_client();
        let r = client.call_tool(&ctx(None), "ask_user_question",
            Some(object!({ "question": "Choose", "options": [{ "label": "Option A" }, { "label": "Option B" }] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_options_as_objects_with_text() {
        let (client, _dir) = make_client();
        let r = client.call_tool(&ctx(None), "ask_user_question",
            Some(object!({ "question": "Choose", "options": [{ "text": "First" }, { "text": "Second" }] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_options_as_objects_with_value() {
        let (client, _dir) = make_client();
        let r = client.call_tool(&ctx(None), "ask_user_question",
            Some(object!({ "question": "Choose", "options": [{ "value": "v1" }, { "value": "v2" }] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_options_as_objects_with_name() {
        let (client, _dir) = make_client();
        let r = client.call_tool(&ctx(None), "ask_user_question",
            Some(object!({ "question": "Choose", "options": [{ "name": "n1" }, { "name": "n2" }] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_options_mixed_strings_and_objects() {
        let (client, _dir) = make_client();
        let r = client.call_tool(&ctx(None), "ask_user_question",
            Some(object!({ "question": "Choose", "options": ["string_opt", { "label": "object_opt" }] })),
            CancellationToken::new()).await.unwrap();
        assert!(is_ok(&r));
    }

    #[tokio::test]
    async fn ask_user_missing_arguments() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "ask_user_question",
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Missing arguments"));
    }
}

// ---------------------------------------------------------------------------
// DISPATCH / INTEGRATION TESTS
// ---------------------------------------------------------------------------

mod dispatch {
    use super::*;

    #[tokio::test]
    async fn unknown_tool_name_returns_error() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx(None),
                "nonexistent_tool",
                Some(object!({})),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_err(&r));
        assert!(text(&r).contains("Unknown tool"));
        assert!(text(&r).contains("nonexistent_tool"));
    }

    #[tokio::test]
    async fn working_dir_propagates_to_read() {
        let (client, dir) = make_client();
        write_file(dir.path(), "propagated.txt", "found via working_dir");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "read",
                Some(object!({ "path": "propagated.txt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "found via working_dir");
    }

    #[tokio::test]
    async fn working_dir_propagates_to_write() {
        let (client, dir) = make_client();
        client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "write",
                Some(object!({ "path": "wd_write.txt", "content": "wd content" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("wd_write.txt")).unwrap(),
            "wd content"
        );
    }

    #[tokio::test]
    async fn working_dir_propagates_to_edit() {
        let (client, dir) = make_client();
        write_file(dir.path(), "wd_edit.txt", "before");
        client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "edit",
                Some(object!({ "path": "wd_edit.txt", "before": "before", "after": "after" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("wd_edit.txt")).unwrap(),
            "after"
        );
    }

    #[tokio::test]
    async fn working_dir_propagates_to_scratchpad() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "wd_test", "content": "wd scratchpad" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let r = client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_read",
                Some(object!({ "key": "wd_test" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("wd scratchpad"));
    }

    #[tokio::test]
    async fn working_dir_propagates_to_tree() {
        let (client, dir) = make_client();
        let subdir = dir.path().join("sub");
        fs::create_dir_all(&subdir).unwrap();
        write_file(&subdir, "file.rs", "fn f() {}\n");
        let r = client
            .call_tool(
                &ctx(Some(dir.path().to_path_buf())),
                "tree",
                Some(object!({ "path": "sub", "depth": 2 })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("file.rs"));
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn session_id_propagates_to_shell() {
        let (client, _dir) = make_client();
        let r = client
            .call_tool(
                &ctx_session("session-xyz", None),
                "shell",
                Some(object!({ "command": "printenv AGENT_SESSION_ID" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r).trim(), "session-xyz");
    }

    #[tokio::test]
    async fn read_after_write_roundtrip() {
        let (client, dir) = make_client();
        let path = dir.path().join("roundtrip.txt");
        client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "roundtrip content" })),
            CancellationToken::new()).await.unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "roundtrip content");
    }

    #[tokio::test]
    async fn write_edit_read_roundtrip() {
        let (client, dir) = make_client();
        let path = dir.path().join("roundtrip2.txt");
        client.call_tool(&ctx(None), "write",
            Some(object!({ "path": path.to_string_lossy().to_string(), "content": "original text" })),
            CancellationToken::new()).await.unwrap();
        client.call_tool(&ctx(None), "edit",
            Some(object!({ "path": path.to_string_lossy().to_string(), "before": "original", "after": "modified" })),
            CancellationToken::new()).await.unwrap();
        let r = client
            .call_tool(
                &ctx(None),
                "read",
                Some(object!({ "path": path.to_string_lossy().to_string() })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert_eq!(text(&r), "modified text");
    }

    #[tokio::test]
    async fn scratchpad_write_read_roundtrip() {
        let (client, dir) = make_client();
        let wd = dir.path().to_path_buf();
        client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_write",
                Some(object!({ "key": "rt", "content": "roundtrip note" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        let r = client
            .call_tool(
                &ctx(Some(wd.clone())),
                "scratchpad_read",
                Some(object!({ "key": "rt" })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(is_ok(&r));
        assert!(text(&r).contains("roundtrip note"));
    }
}

// ---------------------------------------------------------------------------
// RESOLVE_PATH UNIT TESTS
// ---------------------------------------------------------------------------

mod resolve_path_unit {
    use super::*;

    #[test]
    fn resolve_absolute_path_unchanged() {
        let r = goose::agents::platform_extensions::developer::edit::resolve_path(
            "/foo/bar",
            Some(std::path::Path::new("/tmp")),
        );
        assert_eq!(r, std::path::PathBuf::from("/foo/bar"));
    }

    #[test]
    fn resolve_relative_with_working_dir() {
        let r = goose::agents::platform_extensions::developer::edit::resolve_path(
            "foo.txt",
            Some(std::path::Path::new("/tmp")),
        );
        assert_eq!(r, std::path::PathBuf::from("/tmp/foo.txt"));
    }

    #[test]
    fn resolve_relative_without_working_dir() {
        let r = goose::agents::platform_extensions::developer::edit::resolve_path("foo.txt", None);
        assert!(r.ends_with("foo.txt"));
    }

    #[test]
    fn resolve_dot_path() {
        let r = goose::agents::platform_extensions::developer::edit::resolve_path(
            ".",
            Some(std::path::Path::new("/tmp")),
        );
        assert_eq!(r, std::path::PathBuf::from("/tmp/."));
    }

    #[test]
    fn resolve_dotdot_path() {
        let r = goose::agents::platform_extensions::developer::edit::resolve_path(
            "../foo",
            Some(std::path::Path::new("/tmp/sub")),
        );
        assert_eq!(r, std::path::PathBuf::from("/tmp/sub/../foo"));
    }
}
