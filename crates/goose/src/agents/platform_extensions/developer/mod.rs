pub mod edit;
pub mod image;
pub mod shell;
mod shell_output_streaming;
pub mod tree;

use crate::agents::extension::PlatformExtensionContext;
use crate::agents::mcp_client::{Error, McpClientTrait};
use crate::agents::ToolCallContext;
use anyhow::Result;
use async_trait::async_trait;
use edit::{
    EditTools, FileEditParams, FileReadMultipleParams, FileReadParams, FileWriteParams,
    ScratchpadReadParams, ScratchpadWriteParams,
};
use image::{ImageReadParams, ImageTool};
use indoc::indoc;
use rmcp::model::{
    Annotations, CallToolResult, ContentBlock, Implementation, InitializeResult, JsonObject,
    ListToolsResult, ServerCapabilities, TextContent, Tool, ToolAnnotations,
};
use schemars::{schema_for, JsonSchema};
use serde::Deserialize;
use serde_json::Value;
use shell::{shell_display_name, ShellOutput, ShellParams, ShellTool};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tree::{TreeParams, TreeTool};

pub static EXTENSION_NAME: &str = "developer";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AskUserQuestionParams {
    /// The question to ask the user.
    pub question: String,
    /// List of predefined options the user can select from by pressing a number key.
    #[serde(deserialize_with = "deserialize_options")]
    pub options: Vec<String>,
}

fn deserialize_options<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let mut result = Vec::with_capacity(raw.len());
    for v in raw {
        match v {
            serde_json::Value::String(s) => result.push(s),
            serde_json::Value::Object(map) => {
                let label = map
                    .get("label")
                    .or_else(|| map.get("text"))
                    .or_else(|| map.get("value"))
                    .or_else(|| map.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                result.push(label);
            }
            other => result.push(other.to_string().trim_matches('"').to_string()),
        }
    }
    Ok(result)
}

fn visible_text(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(
        TextContent::new(text).with_annotations(Annotations::default().with_priority(0.0)),
    )
}

fn terminal_width() -> Option<usize> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mut winsize: libc::winsize = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let fd = std::io::stdout().as_raw_fd();
        unsafe {
            if libc::ioctl(fd, libc::TIOCGWINSZ, &mut winsize) == 0 && winsize.ws_col > 0 {
                return Some(winsize.ws_col as usize);
            }
        }
    }
    std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&w| w > 0)
}

fn terminal_height() -> Option<usize> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let mut winsize = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let fd = std::io::stdout().as_raw_fd();
        unsafe {
            if libc::ioctl(fd, libc::TIOCGWINSZ, &mut winsize) == 0 && winsize.ws_row > 0 {
                return Some(winsize.ws_row as usize);
            }
        }
    }
    std::env::var("LINES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&h| h > 0)
}

fn ask_user_question(params: AskUserQuestionParams) -> CallToolResult {
    use std::io::{IsTerminal, Write};

    if !std::io::stdin().is_terminal() {
        return CallToolResult::success(vec![visible_text(
            "Question asked in non-interactive mode. No response received.",
        )]);
    }

    let reset = "\x1b[0m";
    let dim = "\x1b[38;2;120;125;140m";
    let yellow = "\x1b[38;2;255;206;71m";
    let green = "\x1b[38;2;95;175;120m";
    let fg = "\x1b[38;2;200;202;210m";
    let bg = "\x1b[48;2;42;44;52m";

    let term_w = terminal_width().unwrap_or(80);
    let term_h = terminal_height().unwrap_or(24);
    let left_w = (term_w - 1) / 2;
    let margin = format!("\x1b7\x1b[?69h\x1b[1;{}s\x1b8", left_w);

    let wrap_text = |text: &str, width: usize| -> String {
        let mut result = String::new();
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                result.push('\n');
                result.push_str(&margin);
            }
            let mut col = 0;
            for word in line.split_whitespace() {
                let word_len = word.chars().count();
                if col == 0 {
                    result.push_str(word);
                    col = word_len;
                } else if col + 1 + word_len <= width {
                    result.push(' ');
                    result.push_str(word);
                    col += 1 + word_len;
                } else {
                    result.push('\n');
                    result.push_str(&margin);
                    result.push_str(word);
                    col = word_len;
                }
            }
        }
        result
    };

    let option_count = params.options.len();
    let total_lines = option_count + 3;

    let scroll_end = term_h.saturating_sub(7);
    let lb_height = (scroll_end / 3).max(3);
    let top_end = scroll_end.saturating_sub(lb_height + 1);
    let start_row = top_end.saturating_sub(total_lines).max(1);

    let _ = write!(
        std::io::stdout(),
        "\x1b7\x1b[?69l\x1b[r\x1b[{};1H",
        start_row
    );
    let _ = std::io::stdout().flush();

    let question_text = wrap_text(&params.question, left_w.saturating_sub(4));
    let question_pad = left_w.saturating_sub(question_text.chars().count() + 4);
    let _ = write!(
        std::io::stdout(),
        "\n{}{}{}? {}{}{}",
        margin,
        bg,
        yellow,
        question_text,
        " ".repeat(question_pad),
        reset
    );
    let _ = std::io::stdout().flush();

    for (i, opt) in params.options.iter().enumerate() {
        let num = format!("{}", i + 1);
        let opt_text = wrap_text(opt, left_w.saturating_sub(6));
        let opt_pad = left_w.saturating_sub(opt_text.chars().count() + 6);
        let _ = write!(
            std::io::stdout(),
            "\n{}{}  {}{}{}.{} {}{}{}{}",
            margin,
            bg,
            green,
            num,
            reset,
            bg,
            fg,
            opt_text,
            " ".repeat(opt_pad),
            reset
        );
    }
    let custom_label = format!("{}", option_count + 1);
    let custom_text = "Type your own response";
    let custom_pad = left_w.saturating_sub(custom_text.chars().count() + 6);
    let _ = write!(
        std::io::stdout(),
        "\n{}{}  {}{}{}.{} {}{}{}{}",
        margin,
        bg,
        dim,
        custom_label,
        reset,
        bg,
        dim,
        custom_text,
        " ".repeat(custom_pad),
        reset
    );
    let _ = write!(
        std::io::stdout(),
        "\n{}{}{}{}",
        margin,
        bg,
        " ".repeat(left_w.saturating_sub(2)),
        reset
    );
    let _ = std::io::stdout().flush();

    let rx = crate::question_input::start_question_mode();
    let mut extra_lines = 0usize;
    let response = match rx.recv() {
        Ok(byte) if byte.is_ascii_digit() => {
            let n = (byte - b'0') as usize;
            if n >= 1 && n <= option_count {
                params.options[n - 1].clone()
            } else if n == option_count + 1 {
                extra_lines = 1;
                let prompt_bg = "\x1b[48;2;58;60;72m";
                let prompt_fg = "\x1b[38;2;200;202;210m";
                let dim = "\x1b[38;2;120;125;140m";
                let _ = std::io::stdout().write_all(
                    format!(
                        "{}{}  {}type your response: {}{}{}\n",
                        margin,
                        prompt_bg,
                        dim,
                        prompt_fg,
                        reset,
                        " ".repeat(left_w.saturating_sub(22))
                    )
                    .as_bytes(),
                );
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                while let Ok(b) = rx.recv() {
                    if b == b'\r' || b == b'\n' {
                        if !line.is_empty() {
                            break;
                        }
                        continue;
                    }
                    line.push(b as char);
                }
                line.trim().to_string()
            } else {
                String::new()
            }
        }
        Ok(byte) => {
            let mut line = String::new();
            if byte != b'\r' && byte != b'\n' && byte != 0 {
                line.push(byte as char);
            }
            while let Ok(b) = rx.recv() {
                if b == b'\r' || b == b'\n' {
                    if !line.is_empty() {
                        break;
                    }
                    continue;
                }
                line.push(b as char);
            }
            line.trim().to_string()
        }
        Err(_) => String::new(),
    };
    crate::question_input::end_question_mode();

    for _ in 0..(option_count + 3 + extra_lines) {
        let _ = std::io::stdout()
            .write_all(format!("\x1b[1A\r{}{}", margin, " ".repeat(left_w)).as_bytes());
    }
    let _ = std::io::stdout().flush();

    let _ = write!(
        std::io::stdout(),
        "\x1b8\x1b[?69h\x1b[1;{}r\x1b[1;{}s",
        top_end.max(1),
        left_w
    );
    let _ = std::io::stdout().flush();

    if response.is_empty() {
        let nr_pad = " ".repeat(left_w.saturating_sub(14));
        let _ = std::io::stdout()
            .write_all(format!("{margin}{dim} (no response){nr_pad}{reset}\n").as_bytes());
        CallToolResult::success(vec![visible_text("(no response)")])
    } else {
        let wrapped = wrap_text(&response, left_w.saturating_sub(4));
        let visible_len = 2 + wrapped.chars().count();
        let pad = " ".repeat(left_w.saturating_sub(visible_len));
        let _ = std::io::stdout().write_all(
            format!(
                "{margin}{bg}{dim}› {fg}{}{pad}{reset}\n",
                wrapped,
                pad = pad
            )
            .as_bytes(),
        );
        CallToolResult::success(vec![visible_text(response)])
    }
}

pub struct DeveloperClient {
    info: InitializeResult,
    shell_tool: Arc<ShellTool>,
    edit_tools: Arc<EditTools>,
    tree_tool: Arc<TreeTool>,
    image_tool: Arc<ImageTool>,
}

fn developer_instructions() -> &'static str {
    if cfg!(windows) {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, prefer findstr or Select-String (via shell).
            Then use type or Get-Content to gather the context you need, always reading before
            editing. Use write and edit to efficiently make changes. Test and verify as appropriate.
        "}
    } else {
        indoc! {"
            Use the developer extension to build software and operate a terminal.

            Make sure to use the tools *efficiently* - reading all the content you need in as few
            iterations as possible and then making the requested edits or running commands. You are
            responsible for managing your context window, and to minimize unnecessary turns which
            cost the user money.

            For editing software, prefer the flow of using tree to understand the codebase structure
            and file sizes. When you need to search, prefer rg which correctly respects gitignored
            content. Then use cat or sed to gather the context you need, always reading before editing.
            Use write and edit to efficiently make changes. Test and verify as appropriate.

            When you need to read multiple files (e.g. for a code review), use read_multiple instead
            of separate read calls. This is far more efficient for your context window. You can use
            headers_only=true to survey file sizes first, then read the ones you need with
            max_lines_per_file to limit large files.

            When working on a large task that spans many files (e.g. a codebase review), use
            scratchpad_write to persist your findings and progress to disk. This survives context
            compaction — if your context is compacted, use scratchpad_read to recover your notes
            instead of re-reading all the files. A good pattern is:
            1. scratchpad_write key='file_index' with the list of files to review
            2. After reviewing each file, scratchpad_write key='findings' append=true with findings
            3. If context is compacted, scratchpad_read key='findings' to recover your work

            When running Python scripts or commands, always use `python3` instead of `python`.

            When you need to ask the user a question or need them to make a decision, use the
            ask_user_question tool. It presents a selection toolbar where the user can press a
            number key to pick an option or type their own custom response. Always provide
            meaningful options that cover the likely choices. Do not ask questions via plain
            text — use the tool instead so the user gets a clean selection UI.
        "}
    }
}

impl DeveloperClient {
    pub fn new(context: PlatformExtensionContext) -> Result<Self> {
        let info = InitializeResult::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(EXTENSION_NAME, "1.0.0").with_title("Developer"))
            .with_instructions(developer_instructions());

        Ok(Self {
            info,
            shell_tool: Arc::new(ShellTool::new(context.use_login_shell_path)?),
            edit_tools: Arc::new(EditTools::new()),
            tree_tool: Arc::new(TreeTool::new()),
            image_tool: Arc::new(ImageTool::new()),
        })
    }

    fn schema<T: JsonSchema>() -> JsonObject {
        serde_json::to_value(schema_for!(T))
            .expect("schema serialization should succeed")
            .as_object()
            .expect("schema should serialize to an object")
            .clone()
    }

    pub fn parse_args<T: serde::de::DeserializeOwned>(
        arguments: Option<JsonObject>,
    ) -> Result<T, String> {
        let value = arguments
            .map(Value::Object)
            .ok_or_else(|| "Missing arguments".to_string())?;
        serde_json::from_value(value).map_err(|e| format!("Failed to parse arguments: {e}"))
    }

    pub(crate) fn get_tools() -> Vec<Tool> {
        vec![
            Tool::new(
                "read".to_string(),
                "Read the contents of a file. Supports reading from a specific line number with an optional line limit.".to_string(),
                Self::schema::<FileReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "read_multiple".to_string(),
                "Read multiple files in a single call. Much more efficient than separate read calls \
                 when you need to review several files. Each file is prefixed with a header showing \
                 path and line count. Use headers_only=true to survey file sizes without loading \
                 content. Use max_lines_per_file to limit large files. Output is capped at 100KB \
                 total to protect context window.".to_string(),
                Self::schema::<FileReadMultipleParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read Multiple".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "scratchpad_write".to_string(),
                "Persist a note to disk under a key. Notes survive context compaction, so you can \
                 record findings, file indexes, or task progress and retrieve them later without \
                 re-reading files. Use append=true to add to an existing note. Notes are stored in \
                 .goose/scratchpad/ in the working directory.".to_string(),
                Self::schema::<ScratchpadWriteParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Scratchpad Write".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "scratchpad_read".to_string(),
                "Read a persisted note by key, or list all note keys if no key is provided. \
                 Use this after context compaction to recover your findings and task progress.".to_string(),
                Self::schema::<ScratchpadReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Scratchpad Read".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "write".to_string(),
                "Create a new file or overwrite an existing file. Creates parent directories if needed.".to_string(),
                Self::schema::<FileWriteParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Write".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "edit".to_string(),
                "Edit a file by finding and replacing text. The before text must match exactly and uniquely. Use empty after text to delete.".to_string(),
                Self::schema::<FileEditParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Edit".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(false),
            )),
            Tool::new(
                "shell".to_string(),
                format!(
                    "Execute a shell command in the current dir. Commands run under `{shell}` \
                     (set GOOSE_SHELL to override) - write command strings in that shell's \
                     syntax. Returns an object with stdout and stderr as separate fields. The \
                     output of each stream is limited to up to 2000 lines, and longer outputs \
                     will be saved to a temporary file.",
                    shell = shell_display_name(),
                ),
                Self::schema::<ShellParams>(),
            )
            .with_output_schema::<ShellOutput>()
            .annotate(ToolAnnotations::from_raw(
                Some("Shell".to_string()),
                Some(false),
                Some(true),
                Some(false),
                Some(true),
            )),
            Tool::new(
                "tree".to_string(),
                "List a directory tree with line counts. Traversal respects .gitignore rules.".to_string(),
                Self::schema::<TreeParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Tree".to_string()),
                Some(true),
                Some(false),
                Some(true),
                Some(false),
            )),
            Tool::new(
                "read_image".to_string(),
                "Read an image from a local file path or http(s) URL and return it as image content for the model to inspect. Supports png, jpeg, gif, and webp.".to_string(),
                Self::schema::<ImageReadParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Read Image".to_string()),
                Some(false),
                Some(false),
                Some(true),
                Some(true),
            )),
            Tool::new(
                "ask_user_question".to_string(),
                "Ask the user a question with predefined options. The user can press a number key to select an option or type their own custom response. Use this instead of asking questions in plain text.".to_string(),
                Self::schema::<AskUserQuestionParams>(),
            )
            .annotate(ToolAnnotations::from_raw(
                Some("Ask User".to_string()),
                Some(true),
                Some(false),
                Some(false),
                Some(false),
            )),
        ]
    }
}

#[async_trait]
impl McpClientTrait for DeveloperClient {
    async fn list_tools(
        &self,
        _session_id: &str,
        _next_cursor: Option<String>,
        _cancellation_token: CancellationToken,
    ) -> Result<ListToolsResult, Error> {
        Ok(ListToolsResult {
            tools: Self::get_tools(),
            next_cursor: None,
            meta: None,
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        arguments: Option<JsonObject>,
        cancel_token: CancellationToken,
    ) -> Result<CallToolResult, Error> {
        let working_dir = ctx.working_dir.as_deref();
        match name {
            "read" => match Self::parse_args::<FileReadParams>(arguments) {
                Ok(params) => Ok(self.edit_tools.file_read_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "read_multiple" => match Self::parse_args::<FileReadMultipleParams>(arguments) {
                Ok(params) => Ok(self
                    .edit_tools
                    .file_read_multiple_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "scratchpad_write" => match Self::parse_args::<ScratchpadWriteParams>(arguments) {
                Ok(params) => Ok(self
                    .edit_tools
                    .scratchpad_write_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "scratchpad_read" => match Self::parse_args::<ScratchpadReadParams>(arguments) {
                Ok(params) => Ok(self
                    .edit_tools
                    .scratchpad_read_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "shell" => match Self::parse_args::<ShellParams>(arguments) {
                Ok(params) => Ok(self
                    .shell_tool
                    .shell_with_cwd_and_emitter(
                        params,
                        working_dir,
                        Some(&ctx.session_id),
                        ctx.notification_emitter().cloned(),
                        cancel_token,
                    )
                    .await),
                Err(error) => Ok(ShellTool::error_result(&format!("Error: {error}"), None)),
            },
            "write" => match Self::parse_args::<FileWriteParams>(arguments) {
                Ok(params) => Ok(self.edit_tools.file_write_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "edit" => match Self::parse_args::<FileEditParams>(arguments) {
                Ok(params) => Ok(self.edit_tools.file_edit_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "tree" => match Self::parse_args::<TreeParams>(arguments) {
                Ok(params) => Ok(self.tree_tool.tree_with_cwd(params, working_dir)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "read_image" => match Self::parse_args::<ImageReadParams>(arguments) {
                Ok(params) => Ok(self
                    .image_tool
                    .image_read_with_cwd(params, working_dir)
                    .await),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            "ask_user_question" => match Self::parse_args::<AskUserQuestionParams>(arguments) {
                Ok(params) => Ok(ask_user_question(params)),
                Err(error) => Ok(CallToolResult::error(vec![visible_text(format!(
                    "Error: {error}"
                ))])),
            },
            _ => Ok(CallToolResult::error(vec![visible_text(format!(
                "Error: Unknown tool: {name}"
            ))])),
        }
    }

    fn get_info(&self) -> Option<&InitializeResult> {
        Some(&self.info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionManager;
    use rmcp::model::ContentBlock;
    use rmcp::object;
    use std::fs;

    #[test]
    fn developer_tools_are_flat() {
        let names: Vec<String> = DeveloperClient::get_tools()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();

        assert_eq!(
            names,
            vec![
                "read",
                "read_multiple",
                "scratchpad_write",
                "scratchpad_read",
                "write",
                "edit",
                "shell",
                "tree",
                "read_image",
                "ask_user_question"
            ]
        );
    }

    #[test]
    fn read_image_annotations_reflect_network_access() {
        let read_image = DeveloperClient::get_tools()
            .into_iter()
            .find(|tool| tool.name == "read_image")
            .unwrap();
        let annotations = read_image.annotations.unwrap();

        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(true));
    }

    fn test_context(data_dir: std::path::PathBuf) -> PlatformExtensionContext {
        PlatformExtensionContext {
            extension_manager: None,
            session_manager: Arc::new(SessionManager::new(data_dir)),
            scheduler: None,
            session: None,
            use_login_shell_path: false,
        }
    }

    fn first_text(result: &CallToolResult) -> &str {
        match &result.content[0] {
            ContentBlock::Text(text) => &text.text,
            _ => panic!("expected text content"),
        }
    }

    #[tokio::test]
    async fn developer_client_uses_working_dir_for_file_tools() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let write = client
            .call_tool(
                &ctx,
                "write",
                Some(object!({
                    "path": "notes.txt",
                    "content": "first line"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(write.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "first line"
        );

        let edit = client
            .call_tool(
                &ctx,
                "edit",
                Some(object!({
                    "path": "notes.txt",
                    "before": "first",
                    "after": "updated"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(edit.is_error, Some(false));
        assert_eq!(
            fs::read_to_string(cwd.join("notes.txt")).unwrap(),
            "updated line"
        );
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_passes_session_id_to_shell_tool() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let ctx = ToolCallContext::new("session-789".to_owned(), None, None);

        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "printenv AGENT_SESSION_ID"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert_eq!(first_text(&result), "session-789");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn developer_client_uses_working_dir_for_shell_tool() {
        let temp = tempfile::tempdir().unwrap();
        let client = DeveloperClient::new(test_context(temp.path().join("sessions"))).unwrap();
        let cwd = temp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();

        let ctx = ToolCallContext::new("session".to_owned(), Some(cwd.clone()), None);
        let result = client
            .call_tool(
                &ctx,
                "shell",
                Some(object!({
                    "command": "pwd"
                })),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let observed = std::fs::canonicalize(first_text(&result)).unwrap();
        let expected = std::fs::canonicalize(&cwd).unwrap();
        assert_eq!(observed, expected);
    }
}
