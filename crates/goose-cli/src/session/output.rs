use anstream::{adapter::strip_str, println};
use bat::WrappingMode;
use console::{measure_text_width, style, Color, StyledObject, Term};
use goose::config::Config;
use goose::conversation::message::{
    ActionRequiredData, Message, MessageContent, SystemNotificationContent, SystemNotificationType,
    ToolNameParts, ToolRequest, ToolResponse,
};
use goose::providers::canonical::maybe_get_canonical_model;
#[cfg(target_os = "windows")]
use goose::subprocess::SubprocessExt;
use goose::utils::safe_truncate;
use goose_providers::conversation::token_usage::Usage;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use rmcp::model::{CallToolRequestParams, JsonObject, PromptArgument, Role};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Display;
use std::io::{Error, IsTerminal, Write};
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use super::streaming_buffer::MarkdownBuffer;
use regex::Regex;
use std::sync::LazyLock;

pub const DEFAULT_MIN_PRIORITY: f32 = 0.0;
pub const DEFAULT_CLI_LIGHT_THEME: &str = "GitHub";
pub const DEFAULT_CLI_DARK_THEME: &str = "zenburn";
const OUTPUT_TOKEN_LIMIT_WARNING: &str =
    "Warning: Response reached the model's output-token limit and may be incomplete.";

fn accent<T: Display>(value: T) -> StyledObject<T> {
    style(value).cyan()
}

fn success<T: Display>(value: T) -> StyledObject<T> {
    style(value).green()
}

fn warning<T: Display>(value: T) -> StyledObject<T> {
    style(value).yellow()
}

fn danger<T: Display>(value: T) -> StyledObject<T> {
    style(value).red()
}

// Re-export theme for use in main
#[derive(Clone, Copy)]
pub enum Theme {
    Light,
    Dark,
    Ansi,
}

impl Theme {
    fn as_str(&self) -> String {
        match self {
            Theme::Light => Config::global()
                .get_param::<String>("GOOSE_CLI_LIGHT_THEME")
                .unwrap_or(DEFAULT_CLI_LIGHT_THEME.to_string()),
            Theme::Dark => Config::global()
                .get_param::<String>("GOOSE_CLI_DARK_THEME")
                .unwrap_or(DEFAULT_CLI_DARK_THEME.to_string()),
            Theme::Ansi => "base16".to_string(),
        }
    }

    fn from_config_str(val: &str) -> Self {
        if val.eq_ignore_ascii_case("light") {
            Theme::Light
        } else if val.eq_ignore_ascii_case("ansi") {
            Theme::Ansi
        } else {
            Theme::Dark
        }
    }

    fn as_config_string(&self) -> String {
        match self {
            Theme::Light => "light".to_string(),
            Theme::Dark => "dark".to_string(),
            Theme::Ansi => "ansi".to_string(),
        }
    }
}

thread_local! {
    static CURRENT_THEME: RefCell<Theme> = RefCell::new(
        std::env::var("GOOSE_CLI_THEME").ok()
            .map(|val| Theme::from_config_str(&val))
            .unwrap_or_else(||
                Config::global().get_param::<String>("GOOSE_CLI_THEME").ok()
                    .map(|val| Theme::from_config_str(&val))
                    .unwrap_or(Theme::Ansi)
            )
    );
    static SHOW_FULL_TOOL_OUTPUT: RefCell<bool> = RefCell::new(
        Config::global().get_param::<bool>("GOOSE_SHOW_FULL_OUTPUT").unwrap_or(false)
    );
}

pub fn set_theme(theme: Theme) {
    let config = Config::global();
    config
        .set_param("GOOSE_CLI_THEME", theme.as_config_string())
        .expect("Failed to set theme");
    CURRENT_THEME.with(|t| *t.borrow_mut() = theme);

    let config = Config::global();
    let theme_str = match theme {
        Theme::Light => "light",
        Theme::Dark => "dark",
        Theme::Ansi => "ansi",
    };

    if let Err(e) = config.set_param("GOOSE_CLI_THEME", theme_str) {
        eprintln!("Failed to save theme setting to config: {}", e);
    }
}

pub fn get_theme() -> Theme {
    CURRENT_THEME.with(|t| *t.borrow())
}

pub fn toggle_full_tool_output() -> bool {
    SHOW_FULL_TOOL_OUTPUT.with(|s| {
        let mut val = s.borrow_mut();
        *val = !*val;
        *val
    })
}

pub fn get_show_full_tool_output() -> bool {
    SHOW_FULL_TOOL_OUTPUT.with(|s| *s.borrow())
}

// Simple wrapper around spinner to manage its state
#[derive(Default)]
pub struct ThinkingIndicator {
    spinner: Option<cliclack::ProgressBar>,
}

impl ThinkingIndicator {
    pub fn show(&mut self) {}

    pub fn hide(&mut self) {}

    pub fn is_shown(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone)]
pub struct PromptInfo {
    pub name: String,
    pub description: Option<String>,
    pub arguments: Option<Vec<PromptArgument>>,
    pub extension: Option<String>,
}

// Global thinking indicator
thread_local! {
    static THINKING: RefCell<ThinkingIndicator> = RefCell::new(ThinkingIndicator::default());
}

pub fn show_thinking() {
    if std::io::stdout().is_terminal() {
        THINKING.with(|t| t.borrow_mut().show());
    }
}

pub fn hide_thinking() {
    if std::io::stdout().is_terminal() {
        THINKING.with(|t| t.borrow_mut().hide());
    }
}

pub fn run_status_hook(status: &str) {
    if let Ok(hook) = Config::global().get_param::<String>("GOOSE_STATUS_HOOK") {
        let status = status.to_string();
        std::thread::spawn(move || {
            #[cfg(target_os = "windows")]
            let result = std::process::Command::new("cmd")
                .arg("/C")
                .arg(format!("{} {}", hook, status))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .set_no_window()
                .status();

            #[cfg(not(target_os = "windows"))]
            let result = std::process::Command::new("sh")
                .arg("-c")
                .arg(format!("{} {}", hook, status))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();

            let _ = result;
        });
    }
}

pub fn is_showing_thinking() -> bool {
    THINKING.with(|t| t.borrow().is_shown())
}

pub fn set_thinking_message(s: &String) {
    if std::io::stdout().is_terminal() {
        THINKING.with(|t| {
            if let Some(spinner) = t.borrow_mut().spinner.as_mut() {
                spinner.set_message(s);
            }
        });
    }
}

pub fn render_message(message: &Message, debug: bool) {
    if !message.is_user_visible() {
        return;
    }
    let message = message.user_visible_content();
    let theme = get_theme();

    let is_assistant = message.role == Role::Assistant;
    let is_user = message.role == Role::User;
    let has_text = message
        .content
        .iter()
        .any(|c| matches!(c, MessageContent::Text(_)));
    if is_assistant && has_text {
        print_assistant_group_header();
    }

    for content in &message.content {
        match content {
            MessageContent::ActionRequired(action) => match &action.data {
                ActionRequiredData::ToolConfirmation { tool_name, .. } => {
                    println!("action_required(tool_confirmation): {}", tool_name)
                }
                ActionRequiredData::Elicitation { message, .. } => {
                    println!("action_required(elicitation): {}", message)
                }
                ActionRequiredData::ElicitationResponse { id, .. } => {
                    println!("action_required(elicitation_response): {}", id)
                }
                ActionRequiredData::ToolConfirmationResponse { id, .. } => {
                    println!("action_required(tool_confirmation_response): {}", id)
                }
            },
            MessageContent::Text(text) => {
                if is_assistant {
                    if let Some(formatted) = try_format_json(&text.text) {
                        print_markdown_indented(&format!("```json\n{}\n```", formatted), theme);
                    } else {
                        print_markdown_indented(&text.text, theme);
                    }
                } else if is_user {
                    print_user_message_block(&text.text);
                } else {
                    print_markdown(&text.text, theme);
                }
            }
            MessageContent::ToolRequest(req) => render_tool_request(req, theme, debug),
            MessageContent::ToolResponse(resp) => render_tool_response(resp, debug),
            MessageContent::Image(image) => {
                println!("Image: [data: {}, type: {}]", image.data, image.mime_type);
            }
            MessageContent::Thinking(t) => render_thinking(&t.thinking, theme),
            MessageContent::RedactedThinking(_) => {
                println!("\n{}", style("Thinking:").italic().true_color(84, 129, 153));
                println!(
                    "{}",
                    style(" Thinking was redacted ")
                        .true_color(84, 129, 153)
                        .on_true_color(30, 46, 55)
                );
            }
            MessageContent::SystemNotification(notification) => {
                match notification.notification_type {
                    SystemNotificationType::ThinkingMessage
                    | SystemNotificationType::ProgressMessage => {
                        show_thinking();
                        set_thinking_message(&notification.msg);
                    }
                    SystemNotificationType::InlineMessage => {
                        hide_thinking();
                        println!("\n{} {}", style("·").dim(), &notification.msg);
                    }
                    SystemNotificationType::CreditsExhausted => {
                        render_credits_exhausted_notification(notification);
                    }
                }
            }
            MessageContent::Error(error) => {
                hide_thinking();
                println!("\n{} {}", danger("error:").bold(), &error.message);
            }
            _ => {
                eprintln!("WARNING: Message content type could not be rendered");
            }
        }
    }

    if reached_output_token_limit(&message) {
        render_output_token_limit_warning();
    }
    if is_assistant && has_text {
        print_assistant_group_footer();
    }
    let _ = std::io::stdout().flush();
}

fn print_assistant_group_header() {
    let label = style("shuckie ›").true_color(255, 206, 71).bold();
    let bg = "\x1b[48;2;45;38;18m";
    let reset = "\x1b[0m";
    let term_width = console::Term::stdout()
        .size_checked()
        .map(|(_h, w)| w as usize)
        .unwrap_or(80);
    let visible_len = "shuckie ›".chars().count();
    let pad = " ".repeat(term_width.saturating_sub(visible_len));
    println!("\n{}{}{}{}", bg, label, pad, reset);
    STREAMING_AT_LINE_START.with(|s| s.set(true));
}

fn print_assistant_group_footer() {
    println!();
}

pub fn render_user_message(text: &str) {
    set_last_message(text);
    let bg = "\x1b[48;2;58;60;72m";
    let fg = "\x1b[38;2;200;202;210m";
    let reset = "\x1b[0m";
    let prompt = "> ";

    let term_width = console::Term::stdout()
        .size_checked()
        .map(|(w, _)| w as usize)
        .unwrap_or(80);

    let full = format!("{}{}", prompt, text);
    let display_lines: Vec<String> = wrap_lines(&full, term_width);

    let n = display_lines.len();
    print!("\x1b[{}A", n);
    for line in &display_lines {
        let visible_len = line.chars().count();
        let pad = term_width.saturating_sub(visible_len + 2);
        print!("\r");
        print!("{}{}  {}{}\x1b[K{}", bg, fg, line, " ".repeat(pad), reset);
        print!("\n");
    }
    let _ = std::io::stdout().flush();
}

fn print_user_message_block(text: &str) {
    let bg = "\x1b[48;2;58;60;72m";
    let fg = "\x1b[38;2;200;202;210m";
    let reset = "\x1b[0m";
    let term_width = console::Term::stdout()
        .size_checked()
        .map(|(w, _)| w as usize)
        .unwrap_or(80);
    println!();
    for line in text.lines() {
        let visible_len = line.chars().count();
        let pad = term_width.saturating_sub(visible_len + 2);
        print!("{}{}  {}{}\x1b[K{}\n", bg, fg, line, " ".repeat(pad), reset);
    }
    println!();
}

fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    for line in text.lines() {
        if line.chars().count() <= width {
            result.push(line.to_string());
        } else {
            let mut current = String::new();
            let mut len = 0;
            for word in line.split_whitespace() {
                let word_len = word.chars().count();
                if len == 0 {
                    current = word.to_string();
                    len = word_len;
                } else if len + 1 + word_len <= width {
                    current.push(' ');
                    current.push_str(word);
                    len += 1 + word_len;
                } else {
                    result.push(current.clone());
                    current = word.to_string();
                    len = word_len;
                }
            }
            if !current.is_empty() {
                result.push(current);
            }
        }
    }
    if result.is_empty() {
        result.push(String::new());
    }
    result
}

/// Render a streaming message, using a buffer to accumulate text content
/// and only render when markdown constructs are complete.
pub fn render_message_streaming(
    message: &Message,
    buffer: &mut MarkdownBuffer,
    thinking_header_shown: &mut bool,
    group_header_shown: &mut bool,
    debug: bool,
) {
    if !message.is_user_visible() {
        return;
    }
    let message = message.user_visible_content();
    let theme = get_theme();

    let is_assistant = message.role == Role::Assistant;

    for content in &message.content {
        if !matches!(content, MessageContent::Thinking(_)) {
            if *thinking_header_shown {
                println!();
            }
            *thinking_header_shown = false;
        }

        if is_assistant && matches!(content, MessageContent::Text(_)) && !*group_header_shown {
            flush_markdown_buffer(buffer, theme);
            print_assistant_group_header();
            *group_header_shown = true;
        }

        match content {
            MessageContent::Text(text) => {
                if let Some(safe_content) = buffer.push(&text.text) {
                    if is_assistant {
                        print_streaming_indented(&safe_content);
                    } else {
                        print_markdown(&safe_content, theme);
                    }
                }
            }
            MessageContent::ToolRequest(req) => {
                flush_markdown_buffer(buffer, theme);
                render_tool_request(req, theme, debug);
            }
            MessageContent::ToolResponse(resp) => {
                flush_markdown_buffer(buffer, theme);
                render_tool_response(resp, debug);
            }
            MessageContent::ActionRequired(action) => {
                flush_markdown_buffer(buffer, theme);
                match &action.data {
                    ActionRequiredData::ToolConfirmation { tool_name, .. } => {
                        println!("action_required(tool_confirmation): {}", tool_name)
                    }
                    ActionRequiredData::Elicitation { message, .. } => {
                        println!("action_required(elicitation): {}", message)
                    }
                    ActionRequiredData::ElicitationResponse { id, .. } => {
                        println!("action_required(elicitation_response): {}", id)
                    }
                    ActionRequiredData::ToolConfirmationResponse { id, .. } => {
                        println!("action_required(tool_confirmation_response): {}", id)
                    }
                }
            }
            MessageContent::Image(image) => {
                flush_markdown_buffer(buffer, theme);
                println!("Image: [data: {}, type: {}]", image.data, image.mime_type);
            }
            MessageContent::Thinking(t) => {
                render_thinking_streaming(&t.thinking, buffer, thinking_header_shown, theme);
            }
            MessageContent::RedactedThinking(_) => {
                flush_markdown_buffer(buffer, theme);
                println!("\n{}", style("Thinking:").italic().true_color(84, 129, 153));
                println!(
                    "{}",
                    style(" Thinking was redacted ")
                        .true_color(84, 129, 153)
                        .on_true_color(30, 46, 55)
                );
            }
            MessageContent::SystemNotification(notification) => {
                match notification.notification_type {
                    SystemNotificationType::ThinkingMessage
                    | SystemNotificationType::ProgressMessage => {
                        show_thinking();
                        set_thinking_message(&notification.msg);
                    }
                    SystemNotificationType::InlineMessage => {
                        flush_markdown_buffer(buffer, theme);
                        hide_thinking();
                        println!("\n{} {}", style("·").dim(), &notification.msg);
                    }
                    SystemNotificationType::CreditsExhausted => {
                        flush_markdown_buffer(buffer, theme);
                        render_credits_exhausted_notification(notification);
                    }
                }
            }
            MessageContent::Error(error) => {
                flush_markdown_buffer(buffer, theme);
                hide_thinking();
                println!("\n{} {}", danger("error:").bold(), &error.message);
            }
            _ => {
                flush_markdown_buffer(buffer, theme);
                eprintln!("WARNING: Message content type could not be rendered");
            }
        }
    }

    if reached_output_token_limit(&message) {
        flush_markdown_buffer(buffer, theme);
        render_output_token_limit_warning();
    }
    let _ = std::io::stdout().flush();
}

fn reached_output_token_limit(message: &Message) -> bool {
    message.role == Role::Assistant && message.metadata.output_token_limit_reached
}

fn render_output_token_limit_warning() {
    println!("\n{}", warning(OUTPUT_TOKEN_LIMIT_WARNING));
}

fn render_credits_exhausted_notification(notification: &SystemNotificationContent) {
    hide_thinking();
    println!("\n{} {}", warning("warning:").bold(), &notification.msg);

    if let Some(url) = notification
        .data
        .as_ref()
        .and_then(|d| d.get("top_up_url"))
        .and_then(|v| v.as_str())
    {
        println!("{} {}", style("top up:").dim(), accent(url));
    }
}

pub fn get_credits_top_up_url(message: &Message) -> Option<String> {
    message.content.iter().find_map(|content| {
        let MessageContent::SystemNotification(notification) = content else {
            return None;
        };
        if notification.notification_type != SystemNotificationType::CreditsExhausted {
            return None;
        }
        notification
            .data
            .as_ref()
            .and_then(|d| d.get("top_up_url"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    })
}

pub fn flush_markdown_buffer(buffer: &mut MarkdownBuffer, _theme: Theme) {
    let remaining = buffer.flush();
    if !remaining.is_empty() {
        print_streaming_indented(&remaining);
    }
    STREAMING_AT_LINE_START.with(|at_start| at_start.set(true));
    STREAMING_IN_CODE_BLOCK.with(|in_code| in_code.set(false));
}

pub fn flush_markdown_buffer_current_theme(buffer: &mut MarkdownBuffer) {
    flush_markdown_buffer(buffer, get_theme());
}

pub fn render_text(text: &str, color: Option<Color>, dim: bool) {
    render_text_no_newlines(format!("\n{}\n\n", text).as_str(), color, dim);
}

pub fn render_text_no_newlines(text: &str, color: Option<Color>, dim: bool) {
    if !std::io::stdout().is_terminal() {
        println!("{}", text);
        return;
    }
    let mut styled_text = style(text);
    if dim {
        styled_text = styled_text.dim();
    }
    if let Some(color) = color {
        styled_text = styled_text.fg(color);
    }
    print!("{}", styled_text);
}

pub fn render_enter_plan_mode() {
    println!(
        "\n{} {}\n",
        accent("Entering plan mode.").bold(),
        style("You can provide instructions to create a plan and then act on it. To exit early, type /endplan")
            .dim()
    );
}

pub fn render_act_on_plan() {
    println!(
        "\n{}\n",
        accent("Exiting plan mode and acting on the above plan").bold(),
    );
}

pub fn render_exit_plan_mode() {
    println!("\n{}\n", accent("Exiting plan mode.").bold());
}

pub fn goose_mode_message(text: &str) {
    println!("\n{} {}", accent("mode:"), text);
}

fn should_show_thinking() -> bool {
    Config::global()
        .get_param::<bool>("GOOSE_CLI_SHOW_THINKING")
        .unwrap_or(false)
        && std::io::stdout().is_terminal()
}

fn render_thinking(text: &str, theme: Theme) {
    if should_show_thinking() {
        println!("\n{}", style("Thinking:").dim().italic());
        print_markdown(text, theme);
    }
}

fn render_thinking_streaming(
    thinking: &str,
    buffer: &mut MarkdownBuffer,
    thinking_header_shown: &mut bool,
    _theme: Theme,
) {
    if !*thinking_header_shown {
        flush_markdown_buffer(buffer, _theme);
        println!("\n{}", style("Thinking:").italic().true_color(84, 129, 153));
        *thinking_header_shown = true;
    }
    let dim_color = "\x1b[38;2;84;129;153m";
    let bg_color = "\x1b[48;2;30;46;55m";
    let reset = "\x1b[0m";
    for line in thinking.lines() {
        println!("{}{} {}{}", bg_color, dim_color, line, reset);
    }
}

thread_local! {
    static TOOL_START_TIMES: RefCell<HashMap<String, Instant>> = RefCell::new(HashMap::new());
}

fn render_tool_request(req: &ToolRequest, theme: Theme, debug: bool) {
    TOOL_START_TIMES.with(|times| {
        times.borrow_mut().insert(req.id.clone(), Instant::now());
    });
    match &req.tool_call {
        Ok(call) => {
            let parts = ToolNameParts::from(call.name.as_ref());
            let base_name = parts.tool_name;
            match base_name {
                name if is_shell_tool_name(name) => render_shell_request(call, debug),
                name if is_inline_tool_name(name) => render_inline_request(call, debug),
                name if is_file_tool_name(name) => render_text_editor_request(call, debug),
                "execute_typescript" | "execute_code" => render_execute_code_request(call, debug),
                "delegate" => render_delegate_request(call, debug),
                "subagent" => render_delegate_request(call, debug),
                "todo_write" => render_todo_request(call, debug),
                "ask_user_question" => render_ask_user_question_request(call, debug),
                "load" => {}
                _ => render_default_request(call, debug),
            }
        }
        Err(e) => print_markdown(&e.to_string(), theme),
    }
}

fn render_tool_response(resp: &ToolResponse, debug: bool) {
    let config = Config::global();

    let elapsed = TOOL_START_TIMES.with(|times| {
        times
            .borrow_mut()
            .remove(&resp.id)
            .map(|start| start.elapsed())
    });

    match &resp.tool_result {
        Ok(result) => {
            for content in &result.content {
                let annotations = match content {
                    rmcp::model::ContentBlock::Text(t) => t.annotations.as_ref(),
                    rmcp::model::ContentBlock::Image(i) => i.annotations.as_ref(),
                    rmcp::model::ContentBlock::Audio(a) => a.annotations.as_ref(),
                    rmcp::model::ContentBlock::Resource(r) => r.annotations.as_ref(),
                    rmcp::model::ContentBlock::ResourceLink(r) => r.annotations.as_ref(),
                    _ => None,
                };
                if let Some(audience) = annotations.and_then(|a| a.audience.as_ref()) {
                    if !audience.contains(&rmcp::model::Role::User) {
                        continue;
                    }
                }

                let min_priority = config
                    .get_param::<f32>("GOOSE_CLI_MIN_PRIORITY")
                    .ok()
                    .unwrap_or(DEFAULT_MIN_PRIORITY);

                let priority = annotations.and_then(|a| a.priority);
                if priority.is_some_and(|priority| priority < min_priority)
                    || (priority.is_none() && !debug)
                {
                    continue;
                }

                if debug {
                    println!("{:#?}", content);
                } else if let Some(text) = content.as_text() {
                    print_tool_output(&text.text);
                }
            }
        }
        Err(e) => {
            let err_text = e.to_string();
            let visible_len = 2 + err_text.chars().count();
            let width = Term::stdout()
                .size_checked()
                .map(|(_, w)| w as usize)
                .unwrap_or(80);
            let pad = " ".repeat(width.saturating_sub(visible_len));
            println!(
                "{}{} {}{}{}",
                TOOL_RESPONSE_BG,
                TREE_ANGLE,
                style(&err_text).red().dim(),
                pad,
                "\x1b[0m"
            );
        }
    }

    if let Some(dur) = elapsed {
        let time_color = "\x1b[38;2;120;125;140m";
        let reset = "\x1b[0m";
        let time_text = format!("⏱ {}", format_runtime(dur));
        let visible_len = 2 + time_text.chars().count();
        let width = Term::stdout()
            .size_checked()
            .map(|(_, w)| w as usize)
            .unwrap_or(80);
        let pad = " ".repeat(width.saturating_sub(visible_len));
        println!(
            "{}{} {}{}{}{}",
            TOOL_RESPONSE_BG, TREE_ANGLE, time_color, time_text, pad, reset
        );
        println!();
    }
}

pub(super) fn sanitize_terminal_line(line: &str) -> String {
    let stripped: String = strip_str(line)
        .flat_map(str::chars)
        .filter(|character| *character == '\t' || !character.is_control())
        .collect();
    ANSI_RE.replace_all(&stripped, "").to_string()
}

fn print_tool_output_line(line: &str, is_last: bool) {
    let sanitized = sanitize_terminal_line(line);
    let colored = color_json_line(&color_quotes(&color_paths(&color_urls(&sanitized))));
    let tree = if is_last { TREE_ANGLE } else { TREE_PIPE };
    let visible_len = 1 + 1 + sanitized.chars().count();
    let width = Term::stdout()
        .size_checked()
        .map(|(_, w)| w as usize)
        .unwrap_or(80);
    let pad = " ".repeat(width.saturating_sub(visible_len));
    println!(
        "{}{} {}{}{}",
        TOOL_RESPONSE_BG, tree, colored, pad, "\x1b[0m"
    );
}

fn print_tool_output(text: &str) {
    let width = Term::stdout()
        .size_checked()
        .map(|(_, w)| w as usize)
        .unwrap_or(80);
    if text.is_empty() {
        let pad = " ".repeat(width.saturating_sub(14));
        println!(
            "{}{} (no output){}{}",
            TOOL_RESPONSE_BG, TREE_ANGLE, pad, "\x1b[0m"
        );
        return;
    }
    if !std::io::stdout().is_terminal() {
        print!("{}", text);
        return;
    }
    let formatted = try_format_json(text);
    let text = formatted.as_deref().unwrap_or(text);
    let max_lines = if get_show_full_tool_output() {
        usize::MAX
    } else {
        20
    };
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        let pad = " ".repeat(width.saturating_sub(14));
        println!(
            "{}{} (no output){}{}",
            TOOL_RESPONSE_BG, TREE_ANGLE, pad, "\x1b[0m"
        );
    } else if lines.len() <= max_lines {
        for (idx, line) in lines.iter().enumerate() {
            print_tool_output_line(line, idx == lines.len() - 1);
        }
    } else {
        let head = max_lines / 2;
        let tail = max_lines - head;
        for line in &lines[..head] {
            print_tool_output_line(line, false);
        }
        let hidden_msg = format!(
            "... ({} lines hidden, /toggle to show all)",
            lines.len() - head - tail
        );
        let hidden_visible = 2 + hidden_msg.chars().count();
        let pad = " ".repeat(width.saturating_sub(hidden_visible));
        println!(
            "{}{} {}{}{}",
            TOOL_RESPONSE_BG,
            TREE_PIPE,
            style(&hidden_msg).dim().italic(),
            pad,
            "\x1b[0m"
        );
        for (idx, line) in lines[lines.len() - tail..].iter().enumerate() {
            print_tool_output_line(line, idx == tail - 1);
        }
    }
}

fn is_shell_tool_name(name: &str) -> bool {
    matches!(name, "shell")
}

fn is_inline_tool_name(name: &str) -> bool {
    matches!(
        name,
        "tree"
            | "list_directory"
            | "list_directory_with_sizes"
            | "get_file_info"
            | "search_files"
            | "directory_tree"
            | "analyze"
    )
}

fn is_file_tool_name(name: &str) -> bool {
    matches!(
        name,
        "write"
            | "edit"
            | "read"
            | "read_file"
            | "read_multiple_files"
            | "write_file"
            | "edit_file"
            | "create_directory"
            | "list_directory"
            | "list_directory_with_sizes"
            | "move_file"
            | "search_files"
            | "get_file_info"
            | "directory_tree"
    )
}

pub fn render_error(message: &str) {
    println!("\n  {} {}\n", danger("error:").bold(), message);
}

pub fn render_prompts(prompts: &HashMap<String, Vec<String>>) {
    println!();
    for (extension, prompts) in prompts {
        println!(" {}", accent(extension));
        for prompt in prompts {
            println!("  - {}", style(prompt).cyan());
        }
    }
    println!();
}

pub fn render_prompt_info(info: &PromptInfo) {
    println!();
    if let Some(ext) = &info.extension {
        println!(" {}: {}", accent("Extension"), ext);
    }
    println!(" Prompt: {}", style(&info.name).cyan().bold());
    if let Some(desc) = &info.description {
        println!("\n {}", desc);
    }
    render_arguments(info);
    println!();
}

fn render_arguments(info: &PromptInfo) {
    if let Some(args) = &info.arguments {
        println!("\n Arguments:");
        for arg in args {
            let required = arg.required.unwrap_or(false);
            let req_str = if required {
                style("(required)").bold()
            } else {
                style("(optional)").dim()
            };

            println!(
                "  {} {} {}",
                accent(&arg.name),
                req_str,
                arg.description.as_deref().unwrap_or("")
            );
        }
    }
}

pub fn render_extension_success(name: &str) {
    println!();
    println!("  {} extension `{}`", success("added"), accent(name),);
    println!();
}

pub fn render_extension_error(name: &str, error: &str) {
    println!();
    println!("  {} to add extension {}", danger("failed"), danger(name));
    println!();
    println!("{}", style(error).dim());
    println!();
}

pub fn render_builtin_success(names: &str) {
    println!();
    println!(
        "  {} builtin{}: {}",
        success("added"),
        if names.contains(',') { "s" } else { "" },
        accent(names)
    );
    println!();
}

pub fn render_builtin_error(names: &str, error: &str) {
    println!();
    println!(
        "  {} to add builtin{}: {}",
        danger("failed"),
        if names.contains(',') { "s" } else { "" },
        danger(names)
    );
    println!();
    println!("{}", style(error).dim());
    println!();
}

fn render_text_editor_request(call: &CallToolRequestParams, debug: bool) {
    let parts = ToolNameParts::from(call.name.as_ref());
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let grey = "\x1b[38;2;180;185;195m";
    let purple = "\x1b[38;2;180;160;220m";
    let reset = "\x1b[0m";
    let label = match parts.extension_name {
        Some(extension_name) => format!(
            "{}{}{} {}{}{}",
            grey,
            parts.tool_name,
            reset,
            purple,
            extension_display_name(extension_name),
            reset,
        ),
        None => format!("{}{}{}", grey, parts.tool_name, reset),
    };

    println!();
    if let Some(args) = &call.arguments {
        let path_val = args.get("path").and_then(|v| v.as_str());
        if let Some(path) = path_val {
            let display = shorten_path(path, debug);
            println!(
                "{} {} {} {}",
                dot,
                label,
                style("path").dim(),
                color_quotes(&color_paths(&color_urls(&display)))
            );
        } else {
            println!("{} {}", dot, label);
        }
    } else {
        println!("{} {}", dot, label);
    }
}

fn format_shell_params_inline(value: &Option<JsonObject>, _debug: bool) -> String {
    let Some(json_object) = value else {
        return String::new();
    };
    let entries: Vec<(&String, &Value)> = json_object.iter().collect();
    let parts: Vec<String> = entries
        .iter()
        .map(|(key, val)| {
            let display = match val {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_string(),
                _ => val.to_string(),
            };
            let colored_value = if *key == "command" || *key == "cmd" {
                color_shell_command(&display)
            } else {
                style(display).green().to_string()
            };
            format!("{}{}: {}", style(*key).dim(), "", colored_value)
        })
        .collect();
    parts.join(&format!(" {} ", TREE_PIPE))
}

fn format_shell_extra_params_inline(value: &Option<JsonObject>, _debug: bool) -> String {
    let Some(json_object) = value else {
        return String::new();
    };
    let entries: Vec<(&String, &Value)> = json_object
        .iter()
        .filter(|(key, _)| *key != "command" && *key != "cmd")
        .collect();
    if entries.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = entries
        .iter()
        .map(|(key, val)| {
            let display = match val {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_string(),
                _ => val.to_string(),
            };
            format!("{}{}: {}", style(*key).dim(), "", style(display).green())
        })
        .collect();
    parts.join(&format!(" {} ", TREE_PIPE))
}

fn format_inline_params(value: &Option<JsonObject>, _debug: bool) -> String {
    let Some(json_object) = value else {
        return String::new();
    };
    let entries: Vec<(&String, &Value)> = json_object.iter().collect();
    let parts: Vec<String> = entries
        .iter()
        .map(|(key, val)| {
            let display = match val {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Null => "null".to_string(),
                _ => val.to_string(),
            };
            let colored_value = if *key == "path" || *key == "file_path" || *key == "directory" {
                color_quotes(&color_paths(&color_urls(&display)))
            } else {
                style(display).green().to_string()
            };
            format!("{}{}: {}", style(*key).dim(), "", colored_value)
        })
        .collect();
    parts.join(&format!(" {} ", TREE_PIPE))
}

fn render_shell_request(call: &CallToolRequestParams, debug: bool) {
    let parts = ToolNameParts::from(call.name.as_ref());
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let grey = "\x1b[38;2;180;185;195m";
    let reset = "\x1b[0m";
    let label = match parts.extension_name {
        Some(extension_name) => format!(
            "{}{}{} {}{}{}",
            grey,
            parts.tool_name,
            reset,
            "\x1b[38;2;180;160;220m",
            extension_display_name(extension_name),
            reset,
        ),
        None => format!("{}{}{}", grey, parts.tool_name, reset),
    };

    let command = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("command").or_else(|| args.get("cmd")))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let extra_params = format_shell_extra_params_inline(&call.arguments, debug);

    println!();
    println!();
    if command.is_empty() && extra_params.is_empty() {
        println!("{} {}", dot, label);
    } else if extra_params.is_empty() {
        println!("{} {} {}", dot, label, color_shell_command(command));
    } else {
        println!(
            "{} {} {} {}",
            dot,
            label,
            color_shell_command(command),
            extra_params
        );
    }
}

fn render_execute_code_request(call: &CallToolRequestParams, debug: bool) {
    let tool_graph = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("tool_graph"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty());

    let Some(tool_graph) = tool_graph else {
        return render_default_request(call, debug);
    };

    let count = tool_graph.len();
    let plural = if count == 1 { "" } else { "s" };
    println!();
    println!(
        "  {} {} {} tool call{}",
        style("▸").dim(),
        style("execute").dim(),
        style(count).dim(),
        plural,
    );

    for (i, node) in tool_graph.iter().filter_map(Value::as_object).enumerate() {
        let tool = node
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let desc = node
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let deps: Vec<_> = node
            .get("depends_on")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|d| (d + 1).to_string())
            .collect();
        let deps_str = if deps.is_empty() {
            String::new()
        } else {
            format!(" (uses {})", deps.join(", "))
        };
        println!(
            "    {}. {} {}{}",
            style(i + 1).dim(),
            style(tool).dim(),
            style(desc).dim(),
            style(deps_str).dim()
        );
    }

    let code = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("code"))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty());
    if code.is_some_and(|_| debug) {
        println!("{}", code.unwrap_or_default());
    }
}

fn render_delegate_request(call: &CallToolRequestParams, debug: bool) {
    print_tool_header(call);
    print_params(&call.arguments, 1, debug);
}

fn render_ask_user_question_request(call: &CallToolRequestParams, _debug: bool) {
    let parts = ToolNameParts::from(call.name.as_ref());
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let grey = "\x1b[38;2;180;185;195m";
    let reset = "\x1b[0m";
    let label = match parts.extension_name {
        Some(extension_name) => format!(
            "{}{}{} {}{}{}",
            grey,
            parts.tool_name,
            reset,
            "\x1b[38;2;180;160;220m",
            extension_display_name(extension_name),
            reset,
        ),
        None => format!("{}{}{}", grey, parts.tool_name, reset),
    };

    let question = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("question"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let options: Vec<String> = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("options"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();

    println!();
    if question.is_empty() && options.is_empty() {
        println!("{} {}", dot, label);
    } else if !question.is_empty() && options.is_empty() {
        println!(
            "{} {} {}",
            dot,
            label,
            color_quotes(&color_paths(&color_urls(question)))
        );
    } else {
        let opts_str = options
            .iter()
            .map(|o| color_quotes(&color_paths(&color_urls(o))))
            .collect::<Vec<_>>()
            .join(" | ");
        println!(
            "{} {} {} {}",
            dot,
            label,
            color_quotes(&color_paths(&color_urls(question))),
            style(&format!("[{}]", opts_str)).dim()
        );
    }
}

fn render_todo_request(call: &CallToolRequestParams, _debug: bool) {
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let reset = "\x1b[0m";

    let content = call
        .arguments
        .as_ref()
        .and_then(|args| args.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let items: Vec<&str> = content
        .lines()
        .map(|l| l.trim_start())
        .filter(|l| {
            l.starts_with("- [x]")
                || l.starts_with("- [X]")
                || l.starts_with("- [~]")
                || l.starts_with("- [ ]")
                || l.starts_with("- ")
                || l.starts_with("* ")
        })
        .collect();

    let count = items.len();
    let header = format!(
        "Updated todo list ({} item{})",
        count,
        if count == 1 { "" } else { "s" }
    );

    println!();
    println!(
        "{} {}",
        dot,
        style(&header).true_color(180, 185, 195).bold()
    );

    if count == 0 {
        return;
    }

    let green = "\x1b[38;2;95;175;120m";
    let yellow = "\x1b[38;2;255;206;71m";
    let grey = "\x1b[38;2;120;125;140m";
    let done_text_color = "\x1b[38;2;120;125;140m";
    let pending_text_color = "\x1b[38;2;200;202;210m";
    let in_progress_text_color = "\x1b[38;2;255;206;71m";

    for (i, line) in items.iter().enumerate() {
        let is_last = i == count - 1;
        let tree = if is_last { TREE_ANGLE } else { TREE_PIPE };

        let (check, text_color, text): (String, &str, String) = if let Some(rest) = line
            .strip_prefix("- [x]")
            .or_else(|| line.strip_prefix("- [X]"))
        {
            (
                format!("{}✓{}", green, reset),
                done_text_color,
                rest.trim().to_string(),
            )
        } else if let Some(rest) = line.strip_prefix("- [~]") {
            (
                format!("{}◔{}", yellow, reset),
                in_progress_text_color,
                rest.trim().to_string(),
            )
        } else if let Some(rest) = line.strip_prefix("- [ ]") {
            (
                format!("{}○{}", grey, reset),
                pending_text_color,
                rest.trim().to_string(),
            )
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            (
                format!("{}○{}", grey, reset),
                pending_text_color,
                rest.trim().to_string(),
            )
        } else {
            continue;
        };

        let num = format!("{}.", i + 1);
        let colored_text = color_quotes(&color_paths(&color_urls(&text)));
        println!(
            "  {} {} {}{}{}{}",
            tree,
            check,
            grey,
            num,
            reset,
            format!("{}{}{}", text_color, colored_text, reset)
        );
    }
}

fn render_inline_request(call: &CallToolRequestParams, debug: bool) {
    let parts = ToolNameParts::from(call.name.as_ref());
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let grey = "\x1b[38;2;180;185;195m";
    let purple = "\x1b[38;2;180;160;220m";
    let reset = "\x1b[0m";
    let label = match parts.extension_name {
        Some(extension_name) => format!(
            "{}{}{} {}{}{}",
            grey,
            parts.tool_name,
            reset,
            purple,
            extension_display_name(extension_name),
            reset,
        ),
        None => format!("{}{}{}", grey, parts.tool_name, reset),
    };

    let params_str = format_inline_params(&call.arguments, debug);
    println!();
    if params_str.is_empty() {
        println!("{} {}", dot, label);
    } else {
        println!("{} {} {}", dot, label, params_str);
    }
}

fn render_default_request(call: &CallToolRequestParams, debug: bool) {
    print_tool_header(call);
    print_params(&call.arguments, 1, debug);
}

fn extension_display_name(name: &str) -> &str {
    match name {
        "code_execution" => "Code Mode",
        _ => name,
    }
}

pub fn format_subagent_tool_call_message(subagent_id: &str, tool_name: &str) -> String {
    let short_id = subagent_id.rsplit('_').next().unwrap_or(subagent_id);
    let parts = ToolNameParts::from(tool_name);

    match parts.extension_name {
        Some(extension_name) => format!(
            "[subagent:{}] {} | {}",
            short_id,
            parts.tool_name,
            extension_display_name(extension_name)
        ),
        None => format!("[subagent:{}] {}", short_id, parts.tool_name),
    }
}

pub fn render_subagent_tool_call(
    subagent_id: &str,
    tool_name: &str,
    arguments: Option<&JsonObject>,
    debug: bool,
) {
    if tool_name == "code_execution__execute_typescript" {
        let tool_graph = arguments
            .and_then(|args| args.get("tool_graph"))
            .and_then(Value::as_array)
            .filter(|arr| !arr.is_empty());
        if let Some(tool_graph) = tool_graph {
            return render_subagent_tool_graph(subagent_id, tool_graph);
        }
    }
    let tool_header = format!(
        "  {} {}",
        style("▸").dim(),
        style(format_subagent_tool_call_message(subagent_id, tool_name)).dim(),
    );
    println!();
    println!("{}", tool_header);
    print_params(&arguments.cloned(), 1, debug);
}

fn render_subagent_tool_graph(subagent_id: &str, tool_graph: &[Value]) {
    let short_id = subagent_id.rsplit('_').next().unwrap_or(subagent_id);
    let count = tool_graph.len();
    let plural = if count == 1 { "" } else { "s" };
    println!();
    println!(
        "  {} {} {} {} tool call{}",
        style("▸").dim(),
        style(format!("[subagent:{}]", short_id)).dim(),
        style("execute_typescript").dim(),
        style(count).dim(),
        plural,
    );

    for (i, node) in tool_graph.iter().filter_map(Value::as_object).enumerate() {
        let tool = node
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let desc = node
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let deps: Vec<_> = node
            .get("depends_on")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|d| (d + 1).to_string())
            .collect();
        let deps_str = if deps.is_empty() {
            String::new()
        } else {
            format!(" (uses {})", deps.join(", "))
        };
        println!(
            "    {}. {} {}{}",
            style(i + 1).dim(),
            style(tool).dim(),
            style(desc).dim(),
            style(deps_str).dim()
        );
    }
}

pub fn print_response_separator() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    let width = Term::stdout()
        .size_checked()
        .map(|(_h, w)| w as usize)
        .unwrap_or(80);
    let sep = "═".repeat(width);
    println!("{}{}{}", "\x1b[38;2;60;60;60m", sep, "\x1b[0m");
    let _ = stdout.flush();
}

pub fn notify_response_complete() {
    clear_last_message();
    let _ = std::io::stdout().write_all(b"\x07");
    let _ = std::io::stdout().flush();
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("notify-send")
            .args([
                "-a",
                "Goose",
                "-i",
                "dialog-information",
                "-u",
                "low",
                "-h",
                "string:desktop-entry:goose",
                "-h",
                "int:transient:1",
                "Goose",
                "Response complete",
            ])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("osascript")
            .args([
                "-e",
                "display notification \"Response complete\" with title \"Goose\"",
            ])
            .spawn();
    }
}

// Helper functions

fn print_tool_header(call: &CallToolRequestParams) {
    let parts = ToolNameParts::from(call.name.as_ref());
    let dot = "\x1b[38;2;95;175;120m\u{23fa}\x1b[0m";
    let grey = "\x1b[38;2;180;185;195m";
    let purple = "\x1b[38;2;180;160;220m";
    let reset = "\x1b[0m";
    let label = match parts.extension_name {
        Some(extension_name) => {
            format!(
                "{}{}{} {}{}{}",
                grey,
                parts.tool_name,
                reset,
                purple,
                extension_display_name(extension_name),
                reset,
            )
        }
        None => format!("{}{}{}", grey, parts.tool_name, reset),
    };
    println!();
    println!();
    println!("{} {}", dot, label);
}

const TREE_PIPE: &str = "\x1b[38;2;120;125;140m│\x1b[0m";
const TREE_ANGLE: &str = "\x1b[38;2;120;125;140m└\x1b[0m";
const TOOL_RESPONSE_BG: &str = "\x1b[48;2;38;40;48m";

static INPUT_WRAP_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PREV_QUEUED_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static INPUT_CURSOR_COL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

static MODEL_INFO: std::sync::OnceLock<std::sync::Mutex<(String, String, usize)>> =
    std::sync::OnceLock::new();

fn model_info_store() -> &'static std::sync::Mutex<(String, String, usize)> {
    MODEL_INFO.get_or_init(|| std::sync::Mutex::new((String::new(), String::new(), 0)))
}

// Respect NO_COLOR, as https://crates.io/crates/console already does
pub fn env_no_color() -> bool {
    // if NO_COLOR is defined at all disable colors
    std::env::var_os("NO_COLOR").is_none()
}

fn print_markdown(content: &str, _theme: Theme) {
    if !std::io::stdout().is_terminal() {
        print!("{}", content);
        return;
    }
    if let Some((before, table, after)) = extract_markdown_table(content) {
        if !before.is_empty() {
            print_markdown_custom(&before);
        }
        print_table(&table, _theme);
        if !after.is_empty() {
            print_markdown(after, _theme);
        }
    } else {
        print_markdown_custom(content);
    }
}

fn print_markdown_custom(content: &str) {
    let reset = "\x1b[0m";
    let default_code_color = "\x1b[38;2;180;200;140m";
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if !in_code_block {
                in_code_block = true;
                code_lang = trimmed
                    .trim_start_matches(|c| c == '`' || c == '~')
                    .trim()
                    .to_string();
                code_lines.clear();
            } else {
                in_code_block = false;
                let is_c = is_c_family_lang(&code_lang);
                for cl in &code_lines {
                    if is_c {
                        println!("  {}", color_c_line(cl));
                    } else {
                        println!("  {}{}{}", default_code_color, cl, reset);
                    }
                }
            }
            println!("{}", color_markdown_line(line));
            continue;
        }
        if in_code_block {
            code_lines.push(line.to_string());
            continue;
        }
        if let Some((num, rest)) = parse_numbered_list_item(line) {
            let num_color = "\x1b[38;2;84;129;153m";
            println!(
                "{}{}{}{}",
                num_color,
                num,
                reset,
                color_markdown_inline(rest)
            );
        } else {
            println!("{}", color_markdown_line(line));
        }
    }
    if in_code_block {
        let is_c = is_c_family_lang(&code_lang);
        for cl in &code_lines {
            if is_c {
                println!("  {}", color_c_line(cl));
            } else {
                println!("  {}{}{}", default_code_color, cl, reset);
            }
        }
    }
}

/// Renders markdown content using bat (no table processing)
///
/// The printer is cached per thread because `PrettyPrinter::new()`
/// deserializes bat's bundled syntax/theme assets; `print()` drains the
/// queued inputs but leaves the printer reusable.
fn print_markdown_raw(content: &str, theme: Theme) {
    let segments = extract_asm_blocks(content);
    thread_local! {
        static PRINTER: RefCell<bat::PrettyPrinter<'static>> =
            RefCell::new(bat::PrettyPrinter::new());
    }
    for seg in segments {
        match seg {
            AsmSegment::Text(text) => {
                PRINTER.with(|printer| {
                    printer
                        .borrow_mut()
                        .input(bat::Input::from_reader(Box::new(std::io::Cursor::new(
                            text.as_bytes().to_vec(),
                        ))))
                        .theme(theme.as_str())
                        .colored_output(env_no_color())
                        .language("Markdown")
                        .wrapping_mode(WrappingMode::NoWrapping(true))
                        .print()
                        .unwrap();
                });
            }
            AsmSegment::Asm(code) => {
                print!("{}", color_asm(&code));
            }
        }
    }
}

fn extract_markdown_table(content: &str) -> Option<(String, Vec<&str>, &str)> {
    let lines: Vec<&str> = content.lines().collect();

    // Track newline positions for safe slicing later
    let newline_indices: Vec<usize> = content
        .bytes()
        .enumerate()
        .filter_map(|(i, b)| if b == b'\n' { Some(i) } else { None })
        .collect();

    // Skip tables inside code blocks
    let mut in_code_block = false;
    let mut table_start = None;
    let mut table_end = None;

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_block = !in_code_block;
            continue;
        }

        if in_code_block {
            continue;
        }

        if trimmed.starts_with('|') && trimmed.ends_with('|') {
            if table_start.is_none() {
                table_start = Some(i);
            }
            table_end = Some(i);
        } else if table_start.is_some() {
            break;
        }
    }

    let start = table_start?;
    let end = table_end?;

    // Need at least header + separator (2 rows minimum)
    if end < start + 1 {
        return None;
    }

    // Require separator to be the second row with proper format
    let separator_line = lines.get(start + 1)?;
    let is_valid_separator = separator_line.trim().starts_with('|')
        && separator_line.trim().ends_with('|')
        && separator_line
            .trim()
            .trim_matches('|')
            .split('|')
            .all(|cell| {
                let t = cell.trim();
                !t.is_empty() && t.chars().all(|c| c == '-' || c == ':' || c == ' ')
            });

    if !is_valid_separator {
        return None;
    }

    let before = lines[..start].join("\n");
    let before = if before.is_empty() {
        before
    } else {
        before + "\n"
    };
    let table = lines[start..=end].to_vec();

    let after = if end + 1 >= lines.len() {
        ""
    } else if let Some(&newline_pos) = newline_indices.get(end) {
        content.get(newline_pos + 1..).unwrap_or("")
    } else {
        ""
    };

    Some((before, table, after))
}

fn print_table(table_lines: &[&str], theme: Theme) {
    use comfy_table::{presets, Cell, CellAlignment, ContentArrangement, Table};

    let mut table = Table::new();
    table.set_content_arrangement(ContentArrangement::Dynamic);

    table.load_preset(presets::ASCII_MARKDOWN);

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut alignments: Vec<CellAlignment> = Vec::new();
    let mut separator_idx = None;

    for (i, line) in table_lines.iter().enumerate() {
        let cells: Vec<String> = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(|s| s.trim().to_string())
            .collect();

        let is_separator = cells.iter().all(|c| {
            let t = c.trim();
            t.chars().all(|ch| ch == '-' || ch == ':') && t.contains('-')
        });
        if is_separator {
            separator_idx = Some(i);
            alignments = cells
                .iter()
                .map(|c| {
                    let t = c.trim();
                    if t.starts_with(':') && t.ends_with(':') {
                        CellAlignment::Center
                    } else if t.ends_with(':') {
                        CellAlignment::Right
                    } else {
                        CellAlignment::Left
                    }
                })
                .collect();
        } else {
            rows.push(cells);
        }
    }

    if separator_idx.is_none() && !rows.is_empty() {
        alignments = vec![CellAlignment::Left; rows[0].len()];
    }

    if let Some(header) = rows.first() {
        let header_cells: Vec<Cell> = header
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let cell = Cell::new(text);
                if let Some(align) = alignments.get(i) {
                    cell.set_alignment(*align)
                } else {
                    cell
                }
            })
            .collect();
        table.set_header(header_cells);
    }

    for row in rows.iter().skip(1) {
        let cells: Vec<Cell> = row
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let cell = Cell::new(text);
                if let Some(align) = alignments.get(i) {
                    cell.set_alignment(*align)
                } else {
                    cell
                }
            })
            .collect();
        table.add_row(cells);
    }

    let table_str = table.to_string();
    for line in table_str.lines() {
        if line.trim().starts_with('|') {
            println!("{}", color_quotes(&color_paths(&color_urls(line))));
        } else {
            println!("{}", color_quotes(&color_paths(&color_urls(line))));
        }
    }
}

const INDENT: &str = "  ";

fn print_value_with_prefix(prefix: &String, value: &Value, debug: bool, key: &str) {
    let prefix_width = measure_text_width(prefix.as_str());
    print!("{}", prefix);
    print_value(value, debug, prefix_width, key)
}

fn color_shell_command(cmd: &str) -> String {
    let cmd_color = "\x1b[38;2;180;200;140m";
    let flag_color = "\x1b[38;2;230;180;80m";
    let pipe_color = "\x1b[38;2;180;140;220m";
    let string_color = "\x1b[38;2;200;180;120m";
    let reset = "\x1b[0m";

    let mut result = String::new();
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    for (i, token) in tokens.iter().enumerate() {
        if i > 0 {
            result.push(' ');
        }
        if i == 0 {
            result.push_str(cmd_color);
            result.push_str(token);
            result.push_str(reset);
        } else if token.starts_with("--") || token.starts_with('-') {
            result.push_str(flag_color);
            result.push_str(token);
            result.push_str(reset);
        } else if matches!(
            *token,
            "|" | "||" | "&&" | ">" | ">>" | "<" | "2>" | "2>&1" | "&" | ";"
        ) {
            result.push_str(pipe_color);
            result.push_str(token);
            result.push_str(reset);
        } else if token.starts_with('"') || token.starts_with('\'') {
            result.push_str(string_color);
            result.push_str(token);
            result.push_str(reset);
        } else {
            result.push_str(&color_quotes(&color_paths(&color_urls(token))));
        }
    }
    result
}

fn print_value(value: &Value, debug: bool, reserve_width: usize, key: &str) {
    let max_width = Term::stdout()
        .size_checked()
        .map(|(_h, w)| (w as usize).saturating_sub(reserve_width));
    let show_full = get_show_full_tool_output();
    let formatted = match value {
        Value::String(s) => {
            let display = match (max_width, debug || show_full) {
                (Some(w), false) if s.len() > w => safe_truncate(s, w),
                _ => s.to_string(),
            };
            if key == "command" || key == "cmd" {
                color_shell_command(&display)
            } else if display.starts_with('/')
                || display.starts_with("~/")
                || display.starts_with("./")
                || display.starts_with("../")
            {
                color_quotes(&color_paths(&color_urls(&display)))
            } else {
                style(display).green().to_string()
            }
        }
        Value::Number(n) => style(n.to_string()).yellow().to_string(),
        Value::Bool(b) => style(b.to_string()).yellow().to_string(),
        Value::Null => style("null".to_string()).dim().to_string(),
        _ => unreachable!(),
    };
    println!("{}", formatted);
}

fn print_params(value: &Option<JsonObject>, depth: usize, debug: bool) {
    if let Some(json_object) = value {
        let entries: Vec<(&String, &Value)> = json_object.iter().collect();
        let last_idx = entries.len().saturating_sub(1);
        for (i, (key, val)) in entries.iter().enumerate() {
            let is_last = i == last_idx;
            let prefix = if depth == 1 {
                if is_last {
                    format!("{} ", TREE_ANGLE)
                } else {
                    format!("{} ", TREE_PIPE)
                }
            } else {
                format!("{}{} ", TREE_PIPE, INDENT.repeat(depth - 1))
            };
            match val {
                Value::Object(obj) => {
                    println!("{}{}:", prefix, style(key).dim());
                    print_params(&Some(obj.clone()), depth + 1, debug);
                }
                Value::Array(arr) => {
                    let all_simple = arr.iter().all(|item| {
                        matches!(
                            item,
                            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
                        )
                    });

                    if all_simple {
                        let values: Vec<String> = arr
                            .iter()
                            .map(|item| match item {
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                Value::Bool(b) => b.to_string(),
                                Value::Null => "null".to_string(),
                                _ => unreachable!(),
                            })
                            .collect();
                        let joined_values = values.join(", ");
                        print_value_with_prefix(
                            &format!("{}{}: ", prefix, style(key).dim()),
                            &Value::String(joined_values),
                            debug,
                            key,
                        );
                    } else {
                        println!("{}{}:", prefix, style(key).dim());
                        for item in arr.iter() {
                            if let Value::Object(obj) = item {
                                println!("{}{}- ", prefix, INDENT);
                                print_params(&Some(obj.clone()), depth + 2, debug);
                            } else {
                                println!("{}{}- {}", prefix, INDENT, item);
                            }
                        }
                    }
                }
                _ => {
                    print_value_with_prefix(
                        &format!("{}{}: ", prefix, style(key).dim()),
                        val,
                        debug,
                        key,
                    );
                }
            }
        }
    }
}

fn shorten_path(path: &str, debug: bool) -> String {
    // In debug mode, return the full path
    if debug {
        return path.to_string();
    }

    let path = Path::new(path);

    // First try to convert to ~ if it's in home directory
    let home = etcetera::home_dir().ok();
    let path_str = if let Some(home) = home {
        if let Ok(stripped) = path.strip_prefix(home) {
            format!("~/{}", stripped.display())
        } else {
            path.display().to_string()
        }
    } else {
        path.display().to_string()
    };

    // If path is already short enough, return as is
    if path_str.len() <= 60 {
        return path_str;
    }

    let parts: Vec<_> = path_str.split('/').collect();

    // If we have 3 or fewer parts, return as is
    if parts.len() <= 3 {
        return path_str;
    }

    // Keep the first component (empty string before root / or ~) and last two components intact
    let mut shortened = vec![parts[0].to_string()];

    // Shorten middle components to their first letter
    for component in &parts[1..parts.len() - 2] {
        if !component.is_empty() {
            shortened.push(component.chars().next().unwrap_or('?').to_string());
        }
    }

    // Add the last two components
    shortened.push(parts[parts.len() - 2].to_string());
    shortened.push(parts[parts.len() - 1].to_string());

    shortened.join("/")
}

pub fn display_session_info(
    resume: bool,
    provider: &str,
    model: &str,
    session_id: &Option<String>,
) {
    set_terminal_title();

    let status = if resume {
        "resuming"
    } else if session_id.is_none() {
        "ephemeral"
    } else {
        "new session"
    };

    let model_display = model.to_string();

    let cwd_display = std::env::current_dir()
        .ok()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    print_startup_banner();

    println!(
        "  {} {} {} {} {}",
        style("●").green(),
        style(status).dim(),
        style("·").dim(),
        style(provider).dim(),
        style(&model_display).cyan(),
    );

    if let Some(id) = session_id {
        println!(
            "  {} {} {}",
            style(id).dim(),
            style("·").dim(),
            style(&cwd_display).dim(),
        );
    } else {
        println!("  {}", style(&cwd_display).dim());
    }
    println!("  {}", style("goose is ready").white());
}

fn set_terminal_title() {
    if !std::io::stdout().is_terminal() {
        return;
    }
    let dir_name = std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    // Sanitize: strip control characters (ESC, BEL, etc.) to prevent terminal escape injection
    let sanitized: String = dir_name.chars().filter(|c| !c.is_control()).collect();
    // OSC 0 sets the terminal window/tab title
    print!("\x1b]0;🪿 {}\x07", sanitized);
    let _ = std::io::stdout().flush();
}

pub fn display_banner(banners: &[String]) {
    for banner in banners {
        for line in banner.lines() {
            println!("{}", line);
        }
    }
}

pub fn display_context_usage(total_tokens: usize, context_limit: usize) {
    use console::style;

    if context_limit == 0 {
        println!(
            "  {}",
            style("context usage unavailable (context limit is 0)").dim()
        );
        return;
    }

    let percentage =
        (((total_tokens as f64 / context_limit as f64) * 100.0).round() as usize).min(100);

    let bar_width = 20;
    let filled = ((percentage as f64 / 100.0) * bar_width as f64).round() as usize;
    let empty = bar_width - filled.min(bar_width);

    let bar = format!("{}{}", "━".repeat(filled), "╌".repeat(empty));
    let colored_bar = if percentage < 50 {
        style(bar).green().dim()
    } else if percentage < 85 {
        style(bar).yellow()
    } else {
        style(bar).red()
    };

    fn format_tokens(n: usize) -> String {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        } else if n >= 1_000 {
            format!("{:.0}k", n as f64 / 1_000.0)
        } else {
            n.to_string()
        }
    }

    println!(
        "  {} {} {}",
        colored_bar,
        style(format!("{}%", percentage)).dim(),
        style(format!(
            "{}/{}",
            format_tokens(total_tokens),
            format_tokens(context_limit)
        ))
        .dim(),
    );
}

fn estimate_cost_usd(provider: &str, model: &str, usage: &Usage) -> Option<f64> {
    let canonical_model = maybe_get_canonical_model(provider, model)?;
    canonical_model.cost.estimate_cost(usage)
}

/// Display cost information, if price data is available.
pub fn display_cost_usage(provider: &str, model: &str, usage: &Usage) {
    if let Some(cost) = estimate_cost_usd(provider, model, usage) {
        use console::style;
        let input_tokens = usage.input_tokens.unwrap_or(0);
        let output_tokens = usage.output_tokens.unwrap_or(0);
        let cache_read = usage.cache_read_input_tokens.unwrap_or(0);
        let cache_write = usage.cache_write_input_tokens.unwrap_or(0);

        let cache_breakdown = match (cache_read, cache_write) {
            (0, 0) => String::new(),
            (read, 0) => format!(" ({} cache read)", read),
            (0, write) => format!(" ({} cache write)", write),
            (read, write) => format!(" ({} cache read, {} cache write)", read, write),
        };

        eprintln!(
            "Cost: {} USD ({} tokens: in {}{}, out {})",
            style(format!("${:.4}", cost)).cyan(),
            input_tokens + output_tokens,
            input_tokens,
            cache_breakdown,
            output_tokens
        );
    }
}

pub struct McpSpinners {
    bars: HashMap<String, ProgressBar>,
    log_spinner: Option<ProgressBar>,
    shell_output_lines: VecDeque<String>,
    multi_bar: MultiProgress,
}

impl McpSpinners {
    pub fn new() -> Self {
        McpSpinners {
            bars: HashMap::new(),
            log_spinner: None,
            shell_output_lines: VecDeque::new(),
            multi_bar: MultiProgress::new(),
        }
    }

    pub fn log(&mut self, _message: &str) {}

    pub fn log_shell_output(&mut self, _lines: Vec<String>, _max_lines: usize) {}

    pub fn update(
        &mut self,
        _token: &str,
        _value: f64,
        _total: Option<f64>,
        _message: Option<&str>,
    ) {
    }

    pub fn hide(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

fn update_recent_lines(
    recent_lines: &mut VecDeque<String>,
    lines: impl IntoIterator<Item = String>,
    max_lines: usize,
) -> String {
    recent_lines.extend(lines);
    while recent_lines.len() > max_lines {
        recent_lines.pop_front();
    }
    recent_lines
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n  ")
}

fn print_markdown_indented(content: &str, _theme: Theme) {
    let num_color = "\x1b[38;2;84;129;153m";
    let reset = "\x1b[0m";
    let default_code_color = "\x1b[38;2;180;200;140m";
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut code_lines: Vec<String> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if !in_code_block {
                in_code_block = true;
                code_lang = trimmed
                    .trim_start_matches(|c| c == '`' || c == '~')
                    .trim()
                    .to_string();
                code_lines.clear();
            } else {
                in_code_block = false;
                let is_c = is_c_family_lang(&code_lang);
                for cl in &code_lines {
                    if is_c {
                        println!("  {}", color_c_line(cl));
                    } else {
                        println!("  {}{}{}", default_code_color, cl, reset);
                    }
                }
            }
            println!("  {}", color_markdown_line(line));
            continue;
        }
        if in_code_block {
            code_lines.push(line.to_string());
            continue;
        }
        if let Some((num, rest)) = parse_numbered_list_item(line) {
            println!(
                "  {}{}{}{}",
                num_color,
                num,
                reset,
                color_markdown_inline(rest)
            );
        } else {
            println!("  {}", color_markdown_line(line));
        }
    }
    if in_code_block {
        let is_c = is_c_family_lang(&code_lang);
        for cl in &code_lines {
            if is_c {
                println!("  {}", color_c_line(cl));
            } else {
                println!("  {}{}{}", default_code_color, cl, reset);
            }
        }
    }
}

thread_local! {
    static STREAMING_AT_LINE_START: std::cell::Cell<bool> = std::cell::Cell::new(true);
    static STREAMING_IN_CODE_BLOCK: std::cell::Cell<bool> = std::cell::Cell::new(false);
    static STREAMING_CODE_LANG: std::cell::RefCell<String> = std::cell::RefCell::new(String::new());
}

fn print_streaming_indented(content: &str) {
    let num_color = "\x1b[38;2;84;129;153m";
    let reset = "\x1b[0m";
    let orange_bg = "\x1b[48;2;50;35;20m";
    let code_color = "\x1b[38;2;180;200;140m";
    let dim_color = "\x1b[38;2;120;125;140m";
    let term_width = Term::stdout()
        .size_checked()
        .map(|(_h, w)| w as usize)
        .unwrap_or(80)
        .saturating_sub(1);
    STREAMING_AT_LINE_START.with(|at_start| {
        STREAMING_IN_CODE_BLOCK.with(|in_code| {
            STREAMING_CODE_LANG.with(|code_lang_cell| {
                let mut result = String::new();
                let mut start = at_start.get();
                let mut in_code_block = in_code.get();
                for line in content.split_inclusive('\n') {
                    let has_nl = line.ends_with('\n');
                    let body = if has_nl {
                        &line[..line.len() - 1]
                    } else {
                        line
                    };
                    let nl = if has_nl { "\n" } else { "" };

                    let trimmed = body.trim_start();
                    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                        if !in_code_block {
                            let lang = trimmed
                                .trim_start_matches(|c| c == '`' || c == '~')
                                .trim()
                                .to_string();
                            *code_lang_cell.borrow_mut() = lang;
                        }
                        in_code_block = !in_code_block;
                        result.push_str("  ");
                        result.push_str(dim_color);
                        result.push_str(body);
                        result.push_str(reset);
                        result.push_str(nl);
                        start = has_nl;
                        continue;
                    }

                    if in_code_block {
                        let lang = code_lang_cell.borrow().clone();
                        result.push_str("  ");
                        if is_c_family_lang(&lang) {
                            result.push_str(&color_c_line(body));
                        } else {
                            result.push_str(code_color);
                            result.push_str(body);
                            result.push_str(reset);
                        }
                        result.push_str(nl);
                        start = has_nl;
                        continue;
                    }

                    let is_question = has_nl
                        && body.trim_end().ends_with('?')
                        && !body.trim_start().starts_with('|')
                        && !body.trim_start().starts_with('#')
                        && !body.contains("  ");

                    if is_question {
                        let visible_len = 2 + body.chars().count();
                        let pad = term_width.saturating_sub(visible_len);
                        result.push_str(orange_bg);
                        result.push_str("  ");
                        result.push_str(&color_quotes(&color_paths(&color_urls(body))));
                        result.push_str(&" ".repeat(pad));
                        result.push_str(reset);
                        result.push_str(nl);
                    } else if start {
                        if let Some((num, rest)) = parse_numbered_list_item(body) {
                            result.push_str("  ");
                            result.push_str(num_color);
                            result.push_str(num);
                            result.push_str(reset);
                            result.push_str(&color_markdown_inline(rest));
                            result.push_str(nl);
                        } else {
                            result.push_str("  ");
                            result.push_str(&color_markdown_line(body));
                            result.push_str(nl);
                        }
                    } else {
                        result.push_str(&color_markdown_inline(body));
                        result.push_str(nl);
                    }
                    start = has_nl;
                }
                at_start.set(start);
                in_code.set(in_code_block);
                print!("{}", result);
            })
        })
    });
    let _ = std::io::stdout().flush();
}

fn color_markdown_line(line: &str) -> String {
    let trimmed = line.trim_start();
    let header_color = "\x1b[38;2;120;170;230m\x1b[1m";
    let bold_color = "\x1b[38;2;200;202;210m\x1b[1m";
    let dim_color = "\x1b[38;2;120;125;140m";
    let reset = "\x1b[0m";

    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        let lang = trimmed.trim_start_matches(|c| c == '`' || c == '~').trim();
        return format!(
            "{}{}{}",
            dim_color,
            if lang.is_empty() {
                trimmed.to_string()
            } else {
                format!("```{}", lang)
            },
            reset
        );
    }

    if trimmed.strip_prefix('#').is_some() {
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if hashes <= 6 {
            let after = &trimmed[hashes..];
            if after.is_empty() || after.starts_with(' ') {
                let content = after.trim();
                return format!(
                    "{}{} {}{}",
                    header_color,
                    "#".repeat(hashes),
                    color_markdown_inline(content),
                    reset
                );
            }
        }
    }

    if trimmed.starts_with("> ") || trimmed == ">" {
        let content = trimmed.strip_prefix("> ").unwrap_or("");
        return format!("{}│ {}{}", dim_color, color_markdown_inline(content), reset);
    }

    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        let content = &trimmed[2..];
        return format!(
            "{}• {}{}",
            bold_color,
            color_markdown_inline(content),
            reset
        );
    }

    if trimmed.starts_with("|") {
        return format!("{}{}{}", dim_color, line, reset);
    }

    color_markdown_inline(line)
}

fn is_c_family_lang(lang: &str) -> bool {
    matches!(
        lang.to_lowercase().as_str(),
        "c" | "cpp"
            | "c++"
            | "cc"
            | "cxx"
            | "h"
            | "hpp"
            | "h++"
            | "hh"
            | "hxx"
            | "objc"
            | "objcpp"
            | "rust"
            | "rs"
            | "go"
            | "java"
            | "javascript"
            | "js"
            | "typescript"
            | "ts"
            | "python"
            | "py"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "bash"
            | "sh"
            | "shell"
            | "zsh"
            | "sql"
    )
}

static C_KEYWORDS: &[&str] = &[
    "auto",
    "break",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constexpr",
    "continue",
    "default",
    "delete",
    "do",
    "double",
    "else",
    "enum",
    "explicit",
    "export",
    "extern",
    "false",
    "float",
    "for",
    "friend",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "namespace",
    "new",
    "noexcept",
    "nullptr",
    "operator",
    "override",
    "private",
    "protected",
    "public",
    "register",
    "reinterpret_cast",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "static_cast",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "typename",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
    "async",
    "await",
    "fn",
    "impl",
    "let",
    "match",
    "move",
    "mut",
    "pub",
    "ref",
    "self",
    "Self",
    "trait",
    "type",
    "use",
    "where",
    "box",
    "crate",
    "enum",
    "mod",
    "super",
    "unsafe",
    "dyn",
    "as",
    "in",
    "ref",
    "func",
    "var",
    "defer",
    "go",
    "range",
    "select",
    "chan",
    "interface",
    "map",
    "package",
    "import",
    "nil",
    "true",
    "false",
    "i8",
    "i16",
    "i32",
    "i64",
    "u8",
    "u16",
    "u32",
    "u64",
    "usize",
    "isize",
    "f32",
    "f64",
    "bool",
    "str",
    "String",
    "Vec",
    "Option",
    "Result",
    "Some",
    "None",
    "Ok",
    "Err",
];

static C_PREPROC: &[&str] = &[
    "#include", "#define", "#undef", "#ifdef", "#ifndef", "#if", "#else", "#elif", "#endif",
    "#pragma", "#error", "#warning", "#line",
];

fn color_c_line(line: &str) -> String {
    let reset = "\x1b[0m";
    let kw_color = "\x1b[38;2;180;140;220m";
    let type_color = "\x1b[38;2;120;170;230m";
    let str_color = "\x1b[38;2;200;180;120m";
    let num_color = "\x1b[38;2;220;180;120m";
    let comment_color = "\x1b[38;2;100;110;120m\x1b[3m";
    let preproc_color = "\x1b[38;2;180;160;220m";
    let fn_color = "\x1b[38;2;220;180;120m";
    let default_color = "\x1b[38;2;180;200;140m";

    let trimmed_start = line.trim_start();
    if trimmed_start.starts_with("//") {
        return format!("{}{}{}", comment_color, line, reset);
    }
    if trimmed_start.starts_with('#') {
        let parts: Vec<&str> = line.splitn(2, char::is_whitespace).collect();
        let preproc = parts[0];
        let rest = parts.get(1).map(|s| *s).unwrap_or("");
        if C_PREPROC.contains(&preproc) {
            return format!(
                "{}{}{} {}{}",
                preproc_color,
                preproc,
                reset,
                default_color,
                color_c_line(rest)
            );
        }
    }

    let mut result = String::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_block_comment = false;

    while i < bytes.len() {
        if in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                result.push_str(comment_color);
                while i < bytes.len() {
                    result.push(bytes[i] as char);
                    if bytes[i] == b'/' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                result.push_str(reset);
                in_block_comment = false;
                continue;
            }
            result.push(bytes[i] as char);
            i += 1;
            continue;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            result.push_str(comment_color);
            result.push_str(&line[i..]);
            result.push_str(reset);
            break;
        }

        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let end = line[i..]
                .find("*/")
                .map(|p| i + p + 2)
                .unwrap_or(line.len());
            result.push_str(comment_color);
            result.push_str(&line[i..end]);
            result.push_str(reset);
            i = end;
            if end >= line.len() {
                in_block_comment = !line[i.saturating_sub(2)..].contains("*/");
            }
            continue;
        }

        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            result.push_str(str_color);
            result.push(quote as char);
            i += 1;
            while i < bytes.len() {
                result.push(bytes[i] as char);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    result.push(bytes[i] as char);
                    i += 1;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            result.push_str(reset);
            continue;
        }

        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if C_KEYWORDS.contains(&word) {
                result.push_str(&format!("{}{}{}", kw_color, word, reset));
            } else if i < bytes.len() && bytes[i] == b'(' {
                result.push_str(&format!("{}{}{}", fn_color, word, reset));
            } else if word
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
            {
                result.push_str(&format!("{}{}{}", type_color, word, reset));
            } else {
                result.push_str(&format!("{}{}{}", default_color, word, reset));
            }
            continue;
        }

        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || bytes[i] == b'.'
                    || bytes[i] == b'x'
                    || bytes[i] == b'X'
                    || bytes[i] == b'a'
                    || bytes[i] == b'b'
                    || bytes[i] == b'c'
                    || bytes[i] == b'd'
                    || bytes[i] == b'e'
                    || bytes[i] == b'f'
                    || bytes[i] == b'A'
                    || bytes[i] == b'B'
                    || bytes[i] == b'C'
                    || bytes[i] == b'D'
                    || bytes[i] == b'E'
                    || bytes[i] == b'F'
                    || bytes[i] == b'L'
                    || bytes[i] == b'l'
                    || bytes[i] == b'u'
                    || bytes[i] == b'U')
            {
                i += 1;
            }
            result.push_str(&format!("{}{}{}", num_color, &line[start..i], reset));
            continue;
        }

        result.push(bytes[i] as char);
        i += 1;
    }

    result
}

static MD_INLINE_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"(`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|~~[^~]+~~|\[[^\]]+\]\([^)]+\))").unwrap()
});

fn color_markdown_inline(text: &str) -> String {
    let code_color = "\x1b[38;2;180;200;140m";
    let bold_color = "\x1b[38;2;200;202;210m\x1b[1m";
    let strike_color = "\x1b[38;2;140;140;150m\x1b[9m";
    let link_color = "\x1b[38;2;120;170;230m";
    let reset = "\x1b[0m";

    let mut result = MD_INLINE_RE
        .replace_all(text, |caps: &regex::Captures| {
            let m = &caps[0];
            if m.starts_with('`') {
                let inner = &m[1..m.len() - 1];
                format!("{}{}{}{}{}", code_color, "`", inner, "`", reset)
            } else if m.starts_with("**") {
                let inner = &m[2..m.len() - 2];
                format!("{}**{}**{}", bold_color, inner, reset)
            } else if m.starts_with("__") {
                let inner = &m[2..m.len() - 2];
                format!("{}__{}__{}", bold_color, inner, reset)
            } else if m.starts_with("~~") {
                let inner = &m[2..m.len() - 2];
                format!("{}~~{}~~{}", strike_color, inner, reset)
            } else if m.starts_with('[') {
                if let Some(bracket_end) = m.find("](") {
                    let link_text = &m[1..bracket_end];
                    let url = &m[bracket_end + 2..m.len() - 1];
                    format!("{}[{}]({}){}", link_color, link_text, url, reset)
                } else {
                    m.to_string()
                }
            } else {
                m.to_string()
            }
        })
        .to_string();

    result = color_quotes(&color_paths(&color_urls(&result)));
    result
}

fn parse_numbered_list_item(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars().peekable();
    let mut num = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() || c == '.' || c == ')' {
            num.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if num.is_empty() || !num.ends_with('.') && !num.ends_with(')') {
        return None;
    }
    let rest = trimmed[num.len()..].trim_start();
    let leading = line.len() - trimmed.len() + num.len();
    Some((&line[..leading], rest))
}

static PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:~|\.|\.\.)?(?:/[\w\-\.]+)+|(?:[\w\-]+/){1,}[\w\-\.]*").unwrap()
});

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s\n"'<>)\]\x1b]+"#).unwrap());

static QUOTE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"\n]*""#).unwrap());

static ANSI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\x1b\][0-9];;.*?(?:\x1b\\|\x07)|\x1b\[[0-9;]*[A-Za-z]|\x1b\][0-9]+;.*?(?:\x1b\\|\x07)",
    )
    .unwrap()
});

fn color_paths(text: &str) -> String {
    PATH_RE
        .replace_all(text, |caps: &regex::Captures| {
            let path = &caps[0];
            if let Some(abs_path) = expand_path(path) {
                let url = format!("file://{}", abs_path);
                format!(
                    "\x1b]8;;{}\x07{}\x1b]8;;\x07",
                    url,
                    color_path_segments(path)
                )
            } else {
                color_path_segments(path)
            }
        })
        .to_string()
}

fn expand_path(path: &str) -> Option<String> {
    if path.starts_with('/') || path.starts_with('~') {
        let expanded = if path.starts_with('~') {
            let home = std::env::var("HOME").ok()?;
            format!("{}{}", home, &path[1..])
        } else {
            path.to_string()
        };
        Some(expanded)
    } else if path.contains('/') {
        std::env::current_dir()
            .ok()
            .map(|cwd| format!("{}/{}", cwd.display(), path))
    } else {
        None
    }
}

fn color_path_segments(path: &str) -> String {
    let light_blue = "\x1b[38;2;140;180;230m";
    let grey = "\x1b[38;2;120;125;140m";
    let mid_blue = "\x1b[38;2;90;130;200m";
    let reset = "\x1b[0m";

    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 1 {
        return format!("{}{}{}", mid_blue, path, reset);
    }

    let mut result = String::new();
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            if i == 0 {
                result.push('/');
            }
            continue;
        }
        if i == parts.len() - 1 {
            result.push_str(&format!("{}{}{}", mid_blue, part, reset));
        } else {
            result.push_str(&format!("{}{}{}", light_blue, part, reset));
        }
        if i < parts.len() - 1 {
            result.push_str(&format!("{}{}{}", grey, '/', reset));
        }
    }
    result
}

fn color_urls(text: &str) -> String {
    URL_RE
        .replace_all(text, |caps: &regex::Captures| {
            let url = &caps[0];
            format!(
                "\x1b]8;;{}\x07\x1b[38;2;100;160;240m{}\x1b[0m\x1b]8;;\x07",
                url, url
            )
        })
        .to_string()
}

fn color_quotes(text: &str) -> String {
    QUOTE_RE
        .replace_all(text, |caps: &regex::Captures| {
            format!("\x1b[38;2;200;180;120m{}\x1b[0m", &caps[0])
        })
        .to_string()
}

fn try_format_json(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let pretty = serde_json::to_string_pretty(&value).ok()?;
    let max_chars = 4000;
    if pretty.chars().count() <= max_chars {
        Some(pretty)
    } else {
        let truncated: String = pretty.chars().take(max_chars).collect();
        Some(format!(
            "{}\n… (truncated, {} total chars)",
            truncated,
            pretty.chars().count()
        ))
    }
}

fn utf8_char_len(first_byte: u8) -> usize {
    if first_byte < 0x80 {
        1
    } else if first_byte < 0xC0 {
        1
    } else if first_byte < 0xE0 {
        2
    } else if first_byte < 0xF0 {
        3
    } else {
        4
    }
}

fn color_json_line(line: &str) -> String {
    let key_color = "\x1b[38;2;120;170;230m";
    let string_color = "\x1b[38;2;180;200;140m";
    let number_color = "\x1b[38;2;220;180;120m";
    let bool_null_color = "\x1b[38;2;180;140;220m";
    let reset = "\x1b[0m";

    let mut result = String::new();
    let mut in_string = false;
    let mut string_start = 0;
    let mut is_key = false;
    let bytes = line.as_bytes();

    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;

        if bytes[i] == 0x1b {
            let seq_start = i;
            i += 1;
            if i < bytes.len() && bytes[i] == b'[' {
                i += 1;
                while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else if i < bytes.len() && bytes[i] == b']' {
                i += 1;
                while i < bytes.len() && bytes[i] != 0x07 && bytes[i] != 0x1b {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == 0x07 {
                    i += 1;
                } else if i + 1 < bytes.len() && bytes[i] == 0x1b && bytes[i + 1] == b'\\' {
                    i += 2;
                }
            } else if i < bytes.len() {
                i += 1;
            }
            if let Some(seq) = line.get(seq_start..i) {
                result.push_str(seq);
            }
            continue;
        }

        if bytes[i] >= 0x80 {
            let ch_len = utf8_char_len(bytes[i]);
            if let Some(ch) = line.get(i..i + ch_len) {
                result.push_str(ch);
            }
            i += ch_len;
            continue;
        }

        if !in_string {
            if c == '"' {
                in_string = true;
                string_start = i;
                is_key = false;
            } else if c == ':' {
                is_key = true;
            } else if c.is_ascii_digit() || c == '-' {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_digit()
                        || bytes[i] == b'.'
                        || bytes[i] == b'-'
                        || bytes[i] == b'e'
                        || bytes[i] == b'E'
                        || bytes[i] == b'+')
                {
                    i += 1;
                }
                let num = &line[start..i];
                result.push_str(number_color);
                result.push_str(num);
                result.push_str(reset);
                continue;
            } else if line[i..].starts_with("true") || line[i..].starts_with("false") {
                let kw = if line[i..].starts_with("true") {
                    "true"
                } else {
                    "false"
                };
                result.push_str(bool_null_color);
                result.push_str(kw);
                result.push_str(reset);
                i += kw.len();
                continue;
            } else if line[i..].starts_with("null") {
                result.push_str(bool_null_color);
                result.push_str("null");
                result.push_str(reset);
                i += 4;
                continue;
            }
            result.push(c);
        } else {
            if c == '"' && (i == 0 || bytes[i - 1] != b'\\') {
                in_string = false;
                let s = &line[string_start..=i];
                if is_key {
                    result.push_str(key_color);
                    result.push_str(s);
                    result.push_str(reset);
                } else if s.contains('\x1b') {
                    result.push_str(s);
                } else {
                    result.push_str(string_color);
                    result.push_str(s);
                    result.push_str(reset);
                }
            }
        }
        i += 1;
    }

    if in_string {
        result.push_str(&line[string_start..]);
    }

    result
}

enum AsmSegment {
    Text(String),
    Asm(String),
}

fn extract_asm_blocks(content: &str) -> Vec<AsmSegment> {
    let mut segments = Vec::new();
    let mut remaining = content;

    while let Some(start) = remaining.find("```asm") {
        if let Some(end) = remaining[start..].find("\n```") {
            let before = &remaining[..start];
            if !before.is_empty() {
                segments.push(AsmSegment::Text(before.to_string()));
            }
            let asm_start = start + 6;
            let asm_end = start + end;
            let asm_code = &remaining[asm_start..asm_end];
            segments.push(AsmSegment::Asm(asm_code.to_string()));
            remaining = &remaining[asm_end + 4..];
        } else {
            break;
        }
    }
    if !remaining.is_empty() {
        segments.push(AsmSegment::Text(remaining.to_string()));
    }

    if segments.is_empty() {
        segments.push(AsmSegment::Text(content.to_string()));
    }
    segments
}

fn color_asm(code: &str) -> String {
    let reset = "\x1b[0m";
    let comment_color = "\x1b[38;2;100;110;120m";
    let label_color = "\x1b[38;2;220;160;80m";
    let instr_color = "\x1b[38;2;120;170;230m";
    let reg_color = "\x1b[38;2;180;140;220m";
    let num_color = "\x1b[38;2;220;180;120m";

    let mut result = String::new();
    for line in code.lines() {
        if let Some(comment_pos) = line.find(';') {
            let code_part = &line[..comment_pos];
            let comment = &line[comment_pos..];
            result.push_str(&color_asm_line(
                code_part,
                instr_color,
                label_color,
                reg_color,
                num_color,
                reset,
            ));
            result.push_str(comment_color);
            result.push_str(comment);
            result.push_str(reset);
        } else {
            result.push_str(&color_asm_line(
                line,
                instr_color,
                label_color,
                reg_color,
                num_color,
                reset,
            ));
        }
        result.push('\n');
    }
    result
}

fn color_asm_line(
    line: &str,
    instr: &str,
    label: &str,
    reg: &str,
    num: &str,
    reset: &str,
) -> String {
    let trimmed = line.trim_start();
    let leading = &line[..line.len() - trimmed.len()];

    if trimmed.is_empty() {
        return line.to_string();
    }

    if trimmed.ends_with(':') {
        return format!("{}{}{}{}", leading, label, trimmed, reset);
    }

    let mut result = String::new();
    result.push_str(leading);

    let mut parts = trimmed.splitn(2, char::is_whitespace);
    if let Some(first) = parts.next() {
        result.push_str(instr);
        result.push_str(first);
        result.push_str(reset);
    }
    if let Some(rest) = parts.next() {
        result.push(' ');
        let colored_rest = rest
            .replace("%eax", &format!("{}%eax{}", reg, reset))
            .replace("%ebx", &format!("{}%ebx{}", reg, reset))
            .replace("%ecx", &format!("{}%ecx{}", reg, reset))
            .replace("%edx", &format!("{}%edx{}", reg, reset))
            .replace("%esi", &format!("{}%esi{}", reg, reset))
            .replace("%edi", &format!("{}%edi{}", reg, reset))
            .replace("%esp", &format!("{}%esp{}", reg, reset))
            .replace("%ebp", &format!("{}%ebp{}", reg, reset))
            .replace("$", &format!("{}${}", num, reset));
        result.push_str(&colored_rest);
    }
    result
}

pub fn render_todo_list(todos: &[(String, String)]) {
    let green = "\x1b[38;2;95;175;120m";
    let yellow = "\x1b[38;2;230;180;80m";
    let grey = "\x1b[38;2;120;130;145m";
    let reset = "\x1b[0m";
    let bar = "\x1b[38;2;90;95;105m│\x1b[0m";
    let corner = "\x1b[38;2;90;95;105m└\x1b[0m";

    println!("\n{} todo", "\x1b[38;2;95;175;120m⏺\x1b[0m");
    for (i, (status, text)) in todos.iter().enumerate() {
        let is_last = i == todos.len() - 1;
        let prefix = if is_last { corner } else { bar };
        let (glyph, color) = match status.as_str() {
            "completed" => ("✓", green),
            "in_progress" => ("◐", yellow),
            _ => ("○", grey),
        };
        println!("{} {}{}{} {}", prefix, color, glyph, reset, text);
    }
    println!();
}

pub fn render_diff(removed: &[&str], added: &[&str], file_path: &str) {
    let term_width = console::Term::stdout()
        .size_checked()
        .map(|(w, _)| w as usize)
        .unwrap_or(80)
        .saturating_sub(1);

    let removed_bg = "\x1b[48;2;45;20;24m";
    let added_bg = "\x1b[48;2;18;38;28m";
    let removed_fg = "\x1b[38;2;120;100;100m";
    let added_fg = "\x1b[38;2;100;120;105m";
    let reset = "\x1b[0m";

    println!("\n  {} {}", style("diff").dim(), file_path);

    for line in removed {
        let visible_len = 3 + line.chars().count();
        let pad = term_width.saturating_sub(visible_len);
        print!(
            "{}{} -{}{}\n",
            removed_bg,
            removed_fg,
            line,
            " ".repeat(pad)
        );
        print!("{}", reset);
    }
    for line in added {
        let visible_len = 3 + line.chars().count();
        let pad = term_width.saturating_sub(visible_len);
        print!("{}{} +{}{}\n", added_bg, added_fg, line, " ".repeat(pad));
        print!("{}", reset);
    }
}

const GOOSE_BANNER: &str = "\x1b[38;2;128;128;128m                                   \x1b[38;2;127;122;120m,\x1b[38;2;126;109;103m╥\x1b[38;2;126;107;101m╥\x1b[38;2;114;103;99m╥\x1b[38;2;96;96;96m▄\x1b[38;2;95;95;95m▄\x1b[38;2;95;95;95m▄\x1b[38;2;101;98;96m▄\x1b[38;2;121;106;101m╥\x1b[38;2;127;119;117m.\x1b[0m\n\x1b[38;2;128;128;128m                                \x1b[38;2;121;113;111m╔\x1b[38;2;121;86;75mΦ\x1b[38;2;83;65;59m▓\x1b[38;2;73;65;63m▓\x1b[38;2;117;92;84mM\x1b[38;2;123;96;87m╨\x1b[38;2;106;89;84m▀\x1b[38;2;79;79;78m▀\x1b[38;2;78;78;78m▀\x1b[38;2;78;78;78m▀\x1b[38;2;86;81;80m▀\x1b[38;2;115;92;85m╩\x1b[38;2;83;71;68m▓\x1b[38;2;55;54;52m█\x1b[38;2;62;59;53m█\x1b[38;2;101;100;98m▄\x1b[0m\n\x1b[38;2;128;128;128m                             \x1b[38;2;127;125;124m.\x1b[38;2;126;109;103m╔\x1b[38;2;103;81;58m▓\x1b[38;2;94;71;30m█\x1b[38;2;143;117;76mÑ\x1b[38;2;131;120;102m`\x1b[38;2;106;106;106m╔\x1b[38;2;91;91;91m▄\x1b[38;2;112;112;112mm   \x1b[38;2;106;106;106m╔\x1b[38;2;94;94;94m▄ \x1b[38;2;136;124;100m,\x1b[38;2;163;129;65m╫\x1b[38;2;196;137;23m╫\x1b[38;2;121;85;17m█\x1b[38;2;83;69;44m█\x1b[38;2;93;92;91m▄\x1b[0m\n\x1b[38;2;128;128;128m                             \x1b[38;2;118;115;114m▐\x1b[38;2;58;40;34m█\x1b[38;2;129;83;14m█\x1b[38;2;226;155;20m╫\x1b[38;2;227;156;21m╫\x1b[38;2;209;150;39m╫\x1b[38;2;145;108;38m▓\x1b[38;2;42;31;9m█\x1b[38;2;138;103;36m█\x1b[38;2;195;146;53m╗\x1b[38;2;195;146;53m╗╗\x1b[38;2;110;81;28m█\x1b[38;2;52;38;11m█\x1b[38;2;171;127;45m▌\x1b[38;2;214;152;34m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫\x1b[38;2;148;101;13m█\x1b[38;2;35;28;15m█\x1b[38;2;96;94;92m▄\x1b[0m\n\x1b[38;2;128;128;128m                             \x1b[38;2;113;113;113m▐\x1b[38;2;28;28;28m█\x1b[38;2;110;75;10m█\x1b[38;2;226;155;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;224;154;20m╫\x1b[38;2;217;148;19m╫\x1b[38;2;224;153;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫\x1b[38;2;222;152;19m╫\x1b[38;2;217;149;19m╫\x1b[38;2;226;155;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫╫\x1b[38;2;223;153;20m╫\x1b[38;2;192;132;18m╣\x1b[38;2;53;38;10m█\x1b[38;2;65;65;65m▌\x1b[0m\n\x1b[38;2;128;128;128m                              \x1b[38;2;101;101;101m╙\x1b[38;2;84;75;58m█\x1b[38;2;98;71;19m█\x1b[38;2;186;128;18m▓\x1b[38;2;204;140;18m▓\x1b[38;2;204;140;18m▓▓▓▓\x1b[38;2;206;140;18m▓\x1b[38;2;214;144;20m╫\x1b[38;2;222;150;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫╫╫╫\x1b[38;2;202;139;18m╣\x1b[38;2;50;34;4m█\x1b[38;2;61;61;61m▌\x1b[0m\n\x1b[38;2;128;128;128m                                \x1b[38;2;111;111;110m╙\x1b[38;2;70;68;64m▀\x1b[38;2;61;59;54m▀\x1b[38;2;46;44;39m█\x1b[38;2;18;14;6m█\x1b[38;2;72;50;6m█\x1b[38;2;103;70;9m█\x1b[38;2;110;73;11m█\x1b[38;2;154;91;19m█\x1b[38;2;152;94;17m▓\x1b[38;2;152;104;13m▓\x1b[38;2;214;147;19m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫╫\x1b[38;2;192;131;17m▓\x1b[38;2;127;89;17m█\x1b[38;2;71;61;44m█\x1b[38;2;89;89;89m▀\x1b[0m\n\x1b[38;2;128;128;128m                                   \x1b[38;2;120;120;120m`\x1b[38;2;99;98;96m╚\x1b[38;2;66;55;35m█\x1b[38;2;117;80;10m█\x1b[38;2;222;152;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;204;140;18m╫\x1b[38;2;188;129;17m▀\x1b[38;2;221;151;19m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫╫\x1b[38;2;141;97;12m█\x1b[38;2;22;20;15m█\x1b[38;2;99;99;99mH\x1b[0m\n\x1b[38;2;128;128;128m                                     \x1b[38;2;82;82;82m▀\x1b[38;2;83;69;41m█\x1b[38;2;131;90;13m█\x1b[38;2;204;140;19m▓\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫\x1b[38;2;221;152;19m╫\x1b[38;2;155;106;14m▓\x1b[38;2;98;74;29m█\x1b[38;2;70;68;66m▀\x1b[38;2;113;113;113m`\x1b[0m\n\x1b[38;2;128;128;128m                                      \x1b[38;2;79;79;79m╫\x1b[38;2;20;19;16m█\x1b[38;2;111;101;83mÑ\x1b[38;2;175;140;73m╨\x1b[38;2;213;151;35m╫\x1b[38;2;225;155;23m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;214;147;19m╫\x1b[38;2;73;50;6m█\x1b[38;2;49;49;49m█\x1b[0m\n\x1b[38;2;128;128;128m                         \x1b[38;2;124;114;111m╔\x1b[38;2;120;89;78m▄\x1b[38;2;82;70;66m▄\x1b[38;2;63;63;62m█\x1b[38;2;64;63;61m█\x1b[38;2;63;62;61m█\x1b[38;2;92;92;91m▄  \x1b[38;2;125;103;95m╦\x1b[38;2;108;80;69m▄\x1b[38;2;68;63;62m█\x1b[38;2;64;63;60m█\x1b[38;2;41;40;38m█\x1b[38;2;24;19;10m█\x1b[38;2;140;110;54m▌\x1b[38;2;154;133;94m╦\x1b[38;2;146;131;102m]\x1b[38;2;214;152;34m╫\x1b[38;2;228;156;20m╫\x1b[38;2;211;140;20m╫\x1b[38;2;163;97;20m▓\x1b[38;2;57;34;7m█\x1b[38;2;27;26;24m█\x1b[38;2;61;61;61m▄\x1b[38;2;63;63;63m█\x1b[38;2;93;93;93m▄\x1b[0m\n\x1b[38;2;128;128;128m                     \x1b[38;2;127;119;117m╓\x1b[38;2;125;104;97m╔\x1b[38;2;121;80;66m╫\x1b[38;2;77;57;51m█\x1b[38;2;59;56;55m█\x1b[38;2;91;83;80m▄\x1b[38;2;86;82;81m▄\x1b[38;2;116;98;65m╫\x1b[38;2;164;117;39m▀\x1b[38;2;119;60;25m█\x1b[38;2;75;35;22m█\x1b[38;2;48;32;22m█\x1b[38;2;67;50;22m█\x1b[38;2;152;104;21m█\x1b[38;2;183;118;27m▓\x1b[38;2;116;67;39m█\x1b[38;2;134;87;22m█\x1b[38;2;140;87;16m█\x1b[38;2;139;76;20m█\x1b[38;2;206;136;20m▓\x1b[38;2;221;154;27m╫\x1b[38;2;217;153;31m╬\x1b[38;2;225;155;22m╫\x1b[38;2;214;142;21m╫\x1b[38;2;159;100;17m█\x1b[38;2;63;32;10m█\x1b[38;2;131;81;15m█\x1b[38;2;148;104;44m▓\x1b[38;2;111;94;83m▄\x1b[38;2;124;109;85m╫\x1b[38;2;89;81;65m╫\x1b[38;2;59;51;47m█\x1b[38;2;111;72;59m▓\x1b[38;2;124;96;86mÑ\x1b[38;2;126;115;111m,\x1b[0m\n\x1b[38;2;128;128;128m                     \x1b[38;2;90;76;71m▓\x1b[38;2;67;43;35m█\x1b[38;2;109;104;103mH\x1b[38;2;80;80;80m▄\x1b[38;2;38;38;38m█\x1b[38;2;13;13;13m█\x1b[38;2;51;51;51m█\x1b[38;2;114;98;69m▀\x1b[38;2;171;127;59m╬\x1b[38;2;133;68;33m█\x1b[38;2;122;50;24m█\x1b[38;2;132;68;34m█\x1b[38;2;161;125;73mM\x1b[38;2;164;135;78m╨\x1b[38;2;132;110;69m╫\x1b[38;2;62;57;51m█\x1b[38;2;64;36;26m█\x1b[38;2;130;77;16m█\x1b[38;2;223;152;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫╫\x1b[38;2;224;153;20m╫\x1b[38;2;125;77;14m█\x1b[38;2;70;40;30m█\x1b[38;2;116;84;73m▀\x1b[38;2;121;64;45m█\x1b[38;2;120;50;26m█\x1b[38;2;125;53;24m█\x1b[38;2;155;83;23m█\x1b[38;2;144;86;43m▓\x1b[38;2;122;87;75m▄ \x1b[38;2;123;105;98m╨\x1b[38;2;121;89;78m╣\x1b[38;2;120;83;71m▄\x1b[38;2;125;112;108mm\x1b[0m\n\x1b[38;2;128;128;128m                   \x1b[38;2;115;115;115m▐\x1b[38;2;38;38;38m█\x1b[38;2;60;60;60m█\x1b[38;2;92;92;92m╟\x1b[38;2;27;27;27m█\x1b[38;2;24;24;24m█\x1b[38;2;55;55;55m█\x1b[38;2;106;104;104mÜ\x1b[38;2;119;106;102m╥\x1b[38;2;126;87;69m╫\x1b[38;2;130;59;26m█\x1b[38;2;122;50;24m█\x1b[38;2;153;90;35m▓\x1b[38;2;177;133;62mM \x1b[38;2;59;59;59m▓\x1b[38;2;9;9;9m█\x1b[38;2;8;4;2m█\x1b[38;2;82;33;16m█\x1b[38;2;150;78;23m█\x1b[38;2;200;128;21m▓\x1b[38;2;222;150;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;223;151;20m╫\x1b[38;2;199;129;20m▓\x1b[38;2;84;54;9m█\x1b[38;2;35;35;35m█ \x1b[38;2;124;119;117m`\x1b[38;2;133;101;79m╟\x1b[38;2;145;75;26m█\x1b[38;2;126;54;24m█\x1b[38;2;120;48;24m█\x1b[38;2;120;49;26m█\x1b[38;2;121;57;34m█\x1b[38;2;138;100;70mÑ\x1b[38;2;113;97;70m╫\x1b[38;2;31;23;18m█\x1b[38;2;91;88;87mÑ\x1b[0m\n\x1b[38;2;128;128;128m                   \x1b[38;2;114;114;114m▐\x1b[38;2;34;34;34m█\x1b[38;2;60;60;60m█\x1b[38;2;109;108;108m╙\x1b[38;2;86;82;81m▀\x1b[38;2;105;101;100m░\x1b[38;2;141;125;101m╔\x1b[38;2;176;132;60m╬\x1b[38;2;145;81;35m█\x1b[38;2;148;76;23m█\x1b[38;2;175;103;22m█\x1b[38;2;139;67;23m█\x1b[38;2;154;95;40m▓\x1b[38;2;174;135;69m╦ \x1b[38;2;101;99;96m╨\x1b[38;2;59;59;59m█\x1b[38;2;16;14;13m█\x1b[38;2;36;16;9m█\x1b[38;2;74;30;15m█\x1b[38;2;115;49;22m█\x1b[38;2;143;75;22m█\x1b[38;2;152;84;21m▓\x1b[38;2;133;73;20m█\x1b[38;2;65;34;18m█\x1b[38;2;67;56;53m█\x1b[38;2;92;92;92m╩  \x1b[38;2;165;135;81m]\x1b[38;2;208;138;24m╫\x1b[38;2;142;70;23m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m█\x1b[38;2;121;49;24m█\x1b[38;2;142;70;23m█\x1b[38;2;116;63;17m█\x1b[38;2;26;17;10m█\x1b[38;2;84;82;82m▌\x1b[0m\n\x1b[38;2;128;128;128m                    \x1b[38;2;120;120;120m`\x1b[38;2;66;66;66m█\x1b[38;2;31;18;14m█\x1b[38;2;104;47;28m█\x1b[38;2;120;54;32m█\x1b[38;2;132;64;29m█\x1b[38;2;160;89;23m█\x1b[38;2;178;106;22m▓\x1b[38;2;177;105;22m▓\x1b[38;2;166;94;22m█\x1b[38;2;181;109;22m▓\x1b[38;2;174;102;22m█\x1b[38;2;167;96;24m█\x1b[38;2;181;115;30m▓\x1b[38;2;149;108;66m▄\x1b[38;2;130;107;90mg\x1b[38;2;143;119;81m░\x1b[38;2;123;86;63m▀\x1b[38;2;88;59;49m█\x1b[38;2;50;44;41m█\x1b[38;2;48;43;41m█\x1b[38;2;48;43;41m█\x1b[38;2;61;56;55m█\x1b[38;2;105;105;104mÜ\x1b[38;2;120;120;120m`\x1b[38;2;133;127;115m,\x1b[38;2;156;132;90m╔\x1b[38;2;177;124;49m╬\x1b[38;2;177;108;27m▓\x1b[38;2;158;89;26m█\x1b[38;2;130;76;48m▀\x1b[38;2;121;72;56m▀\x1b[38;2;121;67;50m█\x1b[38;2;120;51;29m█\x1b[38;2;120;48;24m█\x1b[38;2;118;47;24m█\x1b[38;2;108;45;24m█\x1b[38;2;69;47;40m█\x1b[38;2;63;63;63m█\x1b[38;2;91;91;91m▄\x1b[0m\n\x1b[38;2;128;128;128m                  \x1b[38;2;124;124;124m,\x1b[38;2;109;109;109m╔\x1b[38;2;56;56;56m▓\x1b[38;2;60;36;28m█\x1b[38;2;90;36;18m█\x1b[38;2;115;46;23m█\x1b[38;2;120;48;24m█\x1b[38;2;129;57;24m█\x1b[38;2;152;80;23m█\x1b[38;2;176;104;22m█\x1b[38;2;177;105;22m▓\x1b[38;2;165;93;22m▓\x1b[38;2;181;109;22m▓\x1b[38;2;175;103;22m█\x1b[38;2;166;94;22m▓\x1b[38;2;182;110;22m▓\x1b[38;2;148;76;23m█\x1b[38;2;129;57;24m█\x1b[38;2;148;77;25m█\x1b[38;2;131;74;44m█\x1b[38;2;147;96;53m▄\x1b[38;2;180;134;59m╗\x1b[38;2;145;129;102m.   \x1b[38;2;124;120;119m,\x1b[38;2;132;107;90m╟\x1b[38;2;148;81;30m█\x1b[38;2;130;58;24m█\x1b[38;2;133;78;47m▌\x1b[38;2;151;124;87m░  \x1b[38;2;125;120;117m`\x1b[38;2;130;105;90m╙\x1b[38;2;125;71;50m▓\x1b[38;2;120;48;24m█\x1b[38;2;120;52;30m█\x1b[38;2;123;95;86mN\x1b[38;2;80;77;76m╫\x1b[38;2;26;26;26m█\x1b[38;2;94;94;94m▄\x1b[38;2;117;117;117m,\x1b[38;2;119;119;119m,\x1b[0m\n\x1b[38;2;128;128;128m           \x1b[38;2;127;122;120m,\x1b[38;2;124;102;94m╗\x1b[38;2;99;88;84m▄\x1b[38;2;80;80;80m▄\x1b[38;2;80;80;80m▄▄\x1b[38;2;84;74;55m▓\x1b[38;2;80;58;14m█\x1b[38;2;20;14;3m█\x1b[38;2;58;23;12m█\x1b[38;2;119;48;24m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m██\x1b[38;2;120;48;24m█\x1b[38;2;124;52;24m█\x1b[38;2;148;86;37m█\x1b[38;2;176;130;58m╝\x1b[38;2;139;94;60m▀\x1b[38;2;154;109;60m▀\x1b[38;2;173;127;59m╝\x1b[38;2;135;89;60m▀\x1b[38;2;123;62;39m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m██\x1b[38;2;122;50;24m█\x1b[38;2;132;60;24m█\x1b[38;2;170;101;26m▓\x1b[38;2;154;105;56m▄\x1b[38;2;123;96;86m▄\x1b[38;2;122;95;86m▄\x1b[38;2;122;87;75m╫\x1b[38;2;122;79;65m▀\x1b[38;2;121;75;59m▀\x1b[38;2;120;57;36m█\x1b[38;2;120;49;26m█\x1b[38;2;120;57;35m█\x1b[38;2;122;86;74m▄\x1b[38;2;123;96;87m▄\x1b[38;2;134;99;76m▄\x1b[38;2;173;110;35m▓\x1b[38;2;146;76;25m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m█\x1b[38;2;120;51;27m█\x1b[38;2;119;77;63m▌\x1b[38;2;105;103;102m▐\x1b[38;2;31;31;31m█\x1b[38;2;47;34;10m█\x1b[38;2;88;67;26m█\x1b[38;2;82;78;71m▄\x1b[38;2;80;80;80m▄\x1b[38;2;80;80;80m▄\x1b[38;2;83;83;83m▄\x1b[38;2;112;112;112mm\x1b[0m\n\x1b[38;2;128;128;128m           \x1b[38;2;118;96;89m╣\x1b[38;2;114;72;55m▓\x1b[38;2;130;102;81mÖ\x1b[38;2;117;102;84m╠\x1b[38;2;123;102;63m▀\x1b[38;2;165;115;20m▀\x1b[38;2;171;117;15m▀\x1b[38;2;192;132;17m▀\x1b[38;2;200;137;18m╣\x1b[38;2;50;34;4m█\x1b[38;2;58;23;12m█\x1b[38;2;119;48;24m█\x1b[38;2;120;48;24m█\x1b[38;2;127;55;24m█\x1b[38;2;148;78;26m█\x1b[38;2;180;118;35m▀\x1b[38;2;135;102;68mÖ\x1b[38;2;110;98;95mÜ\x1b[38;2;110;110;109m,\x1b[38;2;110;110;110m,\x1b[38;2;110;110;110m,,\x1b[38;2;110;110;110m,\x1b[38;2;118;107;104m\"\x1b[38;2;142;111;80m╙\x1b[38;2;180;120;37m╣\x1b[38;2;150;81;26m█\x1b[38;2;127;55;24m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m██\x1b[38;2;120;50;26m█\x1b[38;2;122;87;75mÑ\x1b[38;2;124;118;116m, \x1b[38;2;123;111;107m\\\"\x1b[38;2;118;100;94m╠\x1b[38;2;110;91;85m╠\x1b[38;2;109;91;85m╠\x1b[38;2;109;91;85m╠╠\x1b[38;2;111;92;84m╠\x1b[38;2;156;111;55m╫\x1b[38;2;170;106;33m▓\x1b[38;2;126;61;34m█\x1b[38;2;120;51;28m█\x1b[38;2;116;72;57m▌\x1b[38;2;101;98;95m▄\x1b[38;2;44;38;26m█\x1b[38;2;123;84;11m█\x1b[38;2;216;148;19m╫\x1b[38;2;177;122;17m▀\x1b[38;2;132;105;53m▀\x1b[38;2;123;102;63m▀\x1b[38;2;157;110;21m█\x1b[38;2;76;59;27m█\x1b[38;2;68;68;68m▓\x1b[0m\n\x1b[38;2;128;128;128m           \x1b[38;2;68;67;67m█\x1b[38;2;46;32;6m█\x1b[38;2;193;133;20m▓\x1b[38;2;224;154;23m╫\x1b[38;2;225;155;22m╫\x1b[38;2;227;155;20m╫\x1b[38;2;227;155;20m╫\x1b[38;2;191;130;17m▓\x1b[38;2;119;82;11m█\x1b[38;2;29;20;3m█\x1b[38;2;33;13;7m█\x1b[38;2;78;31;16m█\x1b[38;2;114;47;23m█\x1b[38;2;155;101;48m▌\x1b[38;2;150;120;66m╫\x1b[38;2;78;73;63m▄\x1b[38;2;27;26;24m█\x1b[38;2;24;12;8m█\x1b[38;2;54;24;14m█\x1b[38;2;56;25;14m█\x1b[38;2;31;15;9m█\x1b[38;2;5;4;4m█\x1b[38;2;6;6;6m█\x1b[38;2;43;43;43m█\x1b[38;2;87;86;85m▄ \x1b[38;2;163;134;83m╨\x1b[38;2;157;104;49m╣\x1b[38;2;122;51;25m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m██\x1b[38;2;121;49;24m█\x1b[38;2;147;76;25m█\x1b[38;2;154;104;53m▌\x1b[38;2;124;118;113mµ\x1b[38;2;88;88;88m▄\x1b[38;2;65;53;49m█\x1b[38;2;61;32;16m█\x1b[38;2;92;61;13m█\x1b[38;2;102;71;13m█\x1b[38;2;84;58;11m█\x1b[38;2;20;15;7m█\x1b[38;2;45;44;41m█\x1b[38;2;88;86;82m▄\x1b[38;2;119;113;110m░\x1b[38;2;121;71;55m▓\x1b[38;2;76;32;16m█\x1b[38;2;21;14;5m█\x1b[38;2;97;67;10m█\x1b[38;2;127;87;11m█\x1b[38;2;149;102;13m▓\x1b[38;2;213;146;19m╫\x1b[38;2;225;155;22m╫\x1b[38;2;225;155;22m╫\x1b[38;2;213;146;19m╫\x1b[38;2;73;50;7m█\x1b[38;2;49;49;49m█\x1b[0m\n\x1b[38;2;128;128;128m           \x1b[38;2;115;115;115m\\\"\x1b[38;2;95;92;87m║\x1b[38;2;70;58;34m█\x1b[38;2;65;50;23m█\x1b[38;2;65;50;23m███\x1b[38;2;78;65;46m█\x1b[38;2;95;86;82m▌\x1b[38;2;84;82;81m▌\x1b[38;2;42;42;42m█\x1b[38;2;20;8;5m█\x1b[38;2;88;37;20m█\x1b[38;2;105;79;70m▓\x1b[38;2;86;83;77m║\x1b[38;2;48;35;12m█\x1b[38;2;134;91;12m█\x1b[38;2;191;128;18m▀\x1b[38;2;205;134;21m╫\x1b[38;2;206;134;21m╫\x1b[38;2;160;95;20m█\x1b[38;2;91;44;15m█\x1b[38;2;16;8;3m█\x1b[38;2;0;0;0m█\x1b[38;2;35;35;35m█ \x1b[38;2;134;127;114m,\x1b[38;2;132;98;77m╫\x1b[38;2;121;51;27m█\x1b[38;2;120;48;24m█\x1b[38;2;120;48;24m██\x1b[38;2;120;50;26m█\x1b[38;2;135;96;70mÑ\x1b[38;2;112;101;81m╫\x1b[38;2;33;32;30m█\x1b[38;2;8;8;8m█\x1b[38;2;78;51;8m█\x1b[38;2;202;132;20m▓\x1b[38;2;223;151;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;219;150;19m╫\x1b[38;2;185;126;16m▀\x1b[38;2;95;65;8m█\x1b[38;2;40;30;10m█\x1b[38;2;59;46;26m█\x1b[38;2;88;43;23m█\x1b[38;2;64;26;13m█\x1b[38;2;12;10;10m█\x1b[38;2;63;63;63m█\x1b[38;2;81;81;81m▓\x1b[38;2;78;75;70m▓\x1b[38;2;68;55;31m█\x1b[38;2;65;50;23m█\x1b[38;2;65;50;23m█\x1b[38;2;67;54;27m█\x1b[38;2;90;85;76m▌\x1b[38;2;111;111;111m\\\"\x1b[0m\n\x1b[38;2;128;128;128m               \x1b[38;2;125;114;110m╔\x1b[38;2;120;90;79m▄\x1b[38;2;84;72;68m▄\x1b[38;2;105;79;50m▓\x1b[38;2;156;96;30m█\x1b[38;2;86;71;54m▀\x1b[38;2;62;61;61m▀\x1b[38;2;71;63;50m▀\x1b[38;2;105;74;17m█\x1b[38;2;112;77;11m█\x1b[38;2;144;99;14m█\x1b[38;2;216;148;19m╫\x1b[38;2;227;155;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;226;155;20m╫\x1b[38;2;173;119;16m▓\x1b[38;2;96;66;10m█\x1b[38;2;19;14;4m█\x1b[38;2;36;36;35m█\x1b[38;2;79;78;77m▀ \x1b[38;2;159;110;55m╫\x1b[38;2;154;83;24m█\x1b[38;2;122;50;24m█\x1b[38;2;121;49;24m█\x1b[38;2;121;49;24m█\x1b[38;2;120;48;24m█\x1b[38;2;121;50;25m█\x1b[38;2;151;100;53m▌\x1b[38;2;142;117;70m╫\x1b[38;2;67;63;57m▀\x1b[38;2;20;20;20m█\x1b[38;2;46;31;5m█\x1b[38;2;126;86;11m█\x1b[38;2;202;138;18m▓\x1b[38;2;227;155;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;226;155;20m╫\x1b[38;2;224;154;20m╫\x1b[38;2;214;148;22m╫\x1b[38;2;115;91;47m▀\x1b[38;2;62;61;60m▀\x1b[38;2;66;62;55m▀\x1b[38;2;100;73;23m█\x1b[38;2;111;77;13m█\x1b[38;2;103;75;23m█\x1b[38;2;74;68;58m▓\x1b[38;2;100;99;99m▄\x1b[0m\n\x1b[38;2;128;128;128m              \x1b[38;2;111;84;75m╫\x1b[38;2;130;76;32m▓\x1b[38;2;196;130;26m▌\x1b[38;2;151;119;64m▒\x1b[38;2;137;119;86m░\x1b[38;2;157;134;89m░\x1b[38;2;147;131;101m,\x1b[38;2;176;140;72m]\x1b[38;2;214;152;34m╫\x1b[38;2;226;155;22m╫\x1b[38;2;228;156;20m╫\x1b[38;2;228;156;20m╫\x1b[38;2;225;154;20m╫\x1b[38;2;199;136;17m▓\x1b[38;2;186;127;16m▓\x1b[38;2;172;118;18m▓\x1b[38;2;89;66;25m█\x1b[38;2;71;64;53m█\x1b[38;2;81;80;80m▄\x1b[38;2;83;82;80m▄\x1b[38;2;145;110;56m╫\x1b[38;2;177;117;38m╫\x1b[38;2;148;87;38m▓\x1b[38;2;174;106;27m▓\x1b[38;2;171;99;22m█\x1b[38;2;147;75;23m█\x1b[38;2;179;107;22m▓\x1b[38;2;156;84;23m█\x1b[38;2;121;49;24m█\x1b[38;2;120;48;24m█\x1b[38;2;130;58;24m█\x1b[38;2;153;84;27m█\x1b[38;2;180;122;39m╬\x1b[38;2;116;97;67m▄\x1b[38;2;50;50;50m█\x1b[38;2;10;8;6m█\x1b[38;2;48;39;21m█\x1b[38;2;121;87;22m█\x1b[38;2;185;127;16m▓\x1b[38;2;187;128;16m▓\x1b[38;2;210;144;18m╬\x1b[38;2;228;156;20m╫\x1b[38;2;227;156;21m╫\x1b[38;2;216;152;32m╫\x1b[38;2;185;143;63mN\x1b[38;2;147;131;101m,\x1b[38;2;157;134;91m,\x1b[38;2;160;135;88m░\x1b[38;2;166;134;74m╠\x1b[38;2;182;129;27m╫\x1b[38;2;92;67;19m█\x1b[38;2;51;51;51m█\x1b[0m\n\x1b[38;2;128;128;128m              \x1b[38;2;56;56;56m█\x1b[38;2;65;45;8m█\x1b[38;2;205;140;18m▓\x1b[38;2;222;152;20m╫\x1b[38;2;222;152;20m╫\x1b[38;2;222;152;20m╫╫\x1b[38;2;167;115;16m▓\x1b[38;2;108;75;12m█\x1b[38;2;107;74;12m█\x1b[38;2;107;74;12m██\x1b[38;2;105;74;16m█\x1b[38;2;83;72;51m█\x1b[38;2;71;70;69m▀\x1b[38;2;77;77;76m▀\x1b[38;2;114;114;114m`\x1b[38;2;99;99;99m╨\x1b[38;2;71;71;71m▀\x1b[38;2;70;69;69m▀\x1b[38;2;64;44;38m█\x1b[38;2;72;39;14m█\x1b[38;2;100;67;13m█\x1b[38;2;74;41;13m█\x1b[38;2;77;44;13m█\x1b[38;2;100;67;13m█\x1b[38;2;69;36;14m█\x1b[38;2;58;25;14m█\x1b[38;2;58;25;14m█\x1b[38;2;58;25;14m██\x1b[38;2;58;25;14m█\x1b[38;2;59;28;17m█\x1b[38;2;66;56;52m█\x1b[38;2;70;70;70m▀\x1b[38;2;76;76;76m▀\x1b[38;2;114;114;114m`\x1b[38;2;100;99;99m╨\x1b[38;2;71;71;70m▀\x1b[38;2;72;70;68m▀\x1b[38;2;92;73;36m█\x1b[38;2;107;74;12m█\x1b[38;2;107;74;12m██\x1b[38;2;151;104;15m▓\x1b[38;2;218;149;20m╫\x1b[38;2;222;152;20m╫\x1b[38;2;222;152;20m╫\x1b[38;2;222;152;20m╫\x1b[38;2;218;149;19m╫\x1b[38;2;95;66;10m█\x1b[38;2;38;38;38m█\x1b[0m\n\x1b[38;2;128;128;128m              \x1b[38;2;118;118;118m`\x1b[38;2;96;94;89m║\x1b[38;2;63;54;38m█\x1b[38;2;58;49;32m█\x1b[38;2;58;49;32m███\x1b[38;2;84;79;70m▌\x1b[38;2;111;111;111m`\x1b[38;2;111;111;111m`\x1b[38;2;111;111;111m``\x1b[38;2;112;112;112m`\x1b[38;2;122;122;122m`      \x1b[38;2;118;118;118m`\x1b[38;2;111;111;111m`\x1b[38;2;111;111;111m``````````\x1b[38;2;112;112;112m`\x1b[38;2;122;122;122m`      \x1b[38;2;118;118;118m`\x1b[38;2;111;111;111m`\x1b[38;2;111;111;111m``\x1b[38;2;91;88;81m▀\x1b[38;2;60;51;34m█\x1b[38;2;58;49;32m█\x1b[38;2;58;49;32m██\x1b[38;2;60;50;33m█\x1b[38;2;89;85;78m▀\x1b[38;2;116;116;116m`\x1b[0m\n\x1b[0;37;40m \x1b[0;31;40m▄▄██▀▀▀▀▀▀\x1b[0;37;40m  \x1b[0;31;40m███\x1b[0;37;40m     \x1b[0;31;40m███\x1b[0;37;40m \x1b[0;31;40m███\x1b[0;37;40m       \x1b[0;31;40m██\x1b[0;37;40m   \x1b[0;31;40m▄▄██▀▀▀▀▀\x1b[0;37;40m \x1b[0;31;40m███\x1b[0;37;40m     \x1b[0;31;40m███\x1b[0;37;40m  \x1b[0;31;40m▄\x1b[0;31;41m   \x1b[0;31;40m▀▀▀▀█\x1b[0;37;40m \x1b[0;31;40m███▀▀██▄▄\x1b[0;37;40m          \x1b[0;31;40m▄▄██▀▀▀▀▀\x1b[0;37;40m \x1b[0;31;40m███\x1b[0;37;40m        \x1b[0;31;40m███\x1b[0;37;40m  \x1b[0m
\x1b[0;91;41m░░░\x1b[0;31;40m▀\x1b[0;37;40m         \x1b[0;91;41m░░░\x1b[0;37;40m     \x1b[0;91;41m░░░\x1b[0;37;40m \x1b[0;91;41m░░░\x1b[0;37;40m       \x1b[0;91;41m░░\x1b[0;37;40m \x1b[0;31;40m▄\x1b[0;91;41m░░\x1b[0;31;40m▀\x1b[0;37;40m        \x1b[0;91;41m░░░\x1b[0;37;40m     \x1b[0;91;41m░░░\x1b[0;37;40m \x1b[0;91;41m░░░\x1b[0;31;40m▀\x1b[0;37;40m       \x1b[0;91;41m░░░\x1b[0;37;40m    \x1b[0;31;40m▀\x1b[0;91;41m░░\x1b[0;31;40m▄\x1b[0;37;40m      \x1b[0;31;40m▄\x1b[0;91;41m░░\x1b[0;31;40m▀\x1b[0;37;40m        \x1b[0;91;41m░░░\x1b[0;37;40m        \x1b[0;91;41m░░░\x1b[0;37;40m  \x1b[0m
\x1b[0;91;41m▓▓▓\x1b[0;37;40m          \x1b[0;91;41m▓▓▓\x1b[0;37;40m     \x1b[0;91;41m▓▓▓\x1b[0;37;40m \x1b[0;91;41m▓▓▓\x1b[0;37;40m       \x1b[0;91;41m▓▓\x1b[0;37;40m \x1b[0;91;41m▓▓▓\x1b[0;37;40m         \x1b[0;91;41m▓▓▓\x1b[0;37;40m    \x1b[0;91;40m▄\x1b[0;91;41m▓▓\x1b[0;91;40m▀\x1b[0;37;40m \x1b[0;91;41m▓▓▓\x1b[0;37;40m        \x1b[0;91;41m▓▓▓\x1b[0;37;40m     \x1b[0;91;41m▓▓▓\x1b[0;37;40m      \x1b[0;91;41m▓▓▓\x1b[0;37;40m         \x1b[0;91;41m▓▓▓\x1b[0;37;40m        \x1b[0;91;41m▓▓▓\x1b[0;37;40m  \x1b[0m
\x1b[0;93;40m▄▄▄▄▄▄▄▄▄▄▄\x1b[0;37;40m  \x1b[0;93;40m▄▄▄▄▄▄▄▄▄▄▄\x1b[0;37;40m \x1b[0;93;40m▄▄▄\x1b[0;37;40m       \x1b[0;93;40m▄▄\x1b[0;37;40m \x1b[0;93;40m▄▄▄\x1b[0;37;40m         \x1b[0;93;40m▄▄▄▄▄▄▄▄▄▄\x1b[0;37;40m  \x1b[0;93;40m▄▄▄▄▄▄▄\x1b[0;37;40m    \x1b[0;93;40m▄▄▄\x1b[0;37;40m     \x1b[0;93;40m▄▄▄\x1b[0;37;40m      \x1b[0;93;40m▄▄▄\x1b[0;37;40m         \x1b[0;93;40m▄▄▄\x1b[0;37;40m        \x1b[0;93;40m▄▄▄\x1b[0;37;40m  \x1b[0m
\x1b[0;37;40m        \x1b[0;93;40m▀▀\x1b[0;93;43m▓▓\x1b[0;37;40m \x1b[0;93;43m▓▓▓\x1b[0;37;40m     \x1b[0;93;43m▓▓▓\x1b[0;37;40m \x1b[0;93;43m▓▓▓\x1b[0;37;40m       \x1b[0;93;43m▓▓\x1b[0;37;40m \x1b[0;93;43m▓▓▓\x1b[0;37;40m         \x1b[0;93;43m▓▓▓\x1b[0;37;40m   \x1b[0;93;40m▀▀\x1b[0;93;43m▓▓▓\x1b[0;37;40m \x1b[0;93;43m▓▓▓\x1b[0;37;40m        \x1b[0;93;43m▓▓▓\x1b[0;37;40m     \x1b[0;93;43m▓▓▓\x1b[0;37;40m      \x1b[0;93;43m▓▓▓\x1b[0;37;40m         \x1b[0;93;43m▓▓▓\x1b[0;37;40m        \x1b[0;93;43m▓▓▓\x1b[0;37;40m  \x1b[0m
\x1b[0;37;40m         \x1b[0;33;40m▄\x1b[0;93;43m░░\x1b[0;37;40m \x1b[0;93;43m░░░\x1b[0;37;40m     \x1b[0;93;43m░░░\x1b[0;37;40m  \x1b[0;33;40m▀\x1b[0;93;43m░░\x1b[0;33;40m▄▄\x1b[0;37;40m  \x1b[0;33;40m▄▄\x1b[0;93;43m░\x1b[0;33;40m▀\x1b[0;37;40m  \x1b[0;33;40m▀\x1b[0;93;43m░░\x1b[0;33;40m▄▄\x1b[0;37;40m      \x1b[0;93;43m░░░\x1b[0;37;40m     \x1b[0;93;43m░░░\x1b[0;37;40m \x1b[0;93;43m░░░\x1b[0;37;40m      \x1b[0;33;40m▄\x1b[0;37;40m \x1b[0;93;43m░░░\x1b[0;37;40m  \x1b[0;33;40m▄▄\x1b[0;93;43m░░\x1b[0;33;40m▀\x1b[0;37;40m        \x1b[0;33;40m▀\x1b[0;93;43m░░\x1b[0;33;40m▄▄\x1b[0;37;40m      \x1b[0;33;40m▀\x1b[0;93;43m░░\x1b[0;33;40m▄\x1b[0;37;40m       \x1b[0;33;40m▀\x1b[0;93;43m░░\x1b[0;33;40m▄\x1b[0;37;40m \x1b[0m
\x1b[0;37;40m \x1b[0;33;40m▀▀▀▀▀▀▀▀▀▀\x1b[0;37;40m  \x1b[0;33;40m▀▀▀\x1b[0;37;40m     \x1b[0;33;40m▀▀▀\x1b[0;37;40m     \x1b[0;33;40m▀▀▀▀▀\x1b[0;37;40m        \x1b[0;33;40m▀▀▀▀▀▀▀\x1b[0;37;40m \x1b[0;33;40m▀▀▀\x1b[0;37;40m     \x1b[0;33;40m▀▀▀\x1b[0;37;40m \x1b[0;33;40m▀▀▀▀▀▀▀▀▀▀\x1b[0;37;40m \x1b[0;33;40m▀▀▀▀▀▀▀\x1b[0;37;40m              \x1b[0;33;40m▀▀▀▀▀▀▀\x1b[0;37;40m    \x1b[0;33;40m▀▀▀▀▀▀▀\x1b[0;37;40m    \x1b[0;33;40m▀▀\x1b[0m";

pub fn print_startup_banner() {
    if !std::io::stdout().is_terminal() {
        return;
    }
    print!("\n{}\n", GOOSE_BANNER);
    let _ = std::io::stdout().flush();
}

static LAST_MESSAGE: std::sync::OnceLock<std::sync::Mutex<String>> = std::sync::OnceLock::new();

fn last_message_store() -> &'static std::sync::Mutex<String> {
    LAST_MESSAGE.get_or_init(|| std::sync::Mutex::new(String::new()))
}

pub fn set_last_message(msg: &str) {
    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return;
    }
    *last_message_store().lock().unwrap() = trimmed.to_string();
}

pub fn clear_last_message() {
    *last_message_store().lock().unwrap() = String::new();
}

static QUEUED_MESSAGES: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> =
    std::sync::OnceLock::new();

fn queued_messages_store() -> &'static std::sync::Mutex<Vec<String>> {
    QUEUED_MESSAGES.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

pub fn add_queued_message(msg: &str) {
    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return;
    }
    queued_messages_store()
        .lock()
        .unwrap()
        .push(trimmed.to_string());
}

pub fn pop_queued_message() -> Option<String> {
    let mut store = queued_messages_store().lock().unwrap();
    if store.is_empty() {
        None
    } else {
        Some(store.remove(0))
    }
}

pub fn clear_queued_messages() {
    queued_messages_store().lock().unwrap().clear();
}

pub fn queued_message_count() -> usize {
    queued_messages_store().lock().unwrap().len()
}

pub fn render_top_bar() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let width = usize::from(w);
        let bg = "\x1b[48;2;58;60;72m";
        let fg = "\x1b[38;2;200;202;210m";
        let dim = "\x1b[38;2;120;125;140m";
        let reset = "\x1b[0m";
        let msg = last_message_store().lock().unwrap().clone();
        let prefix = format!("{}{}›{} ", bg, dim, fg);
        let prefix_len = 2;
        let avail = width.saturating_sub(prefix_len + 1);
        let truncated: String = if msg.is_empty() {
            String::new()
        } else if msg.chars().count() > avail {
            let taken: String = msg.chars().take(avail.saturating_sub(1)).collect();
            format!("{}…", taken)
        } else {
            msg.clone()
        };
        let visible_len = prefix_len + truncated.chars().count();
        let pad = " ".repeat(width.saturating_sub(visible_len));
        let line = format!("{}{}{}{}", prefix, truncated, pad, reset);
        print!("\x1b7\x1b[1;1H\x1b[2K{}\x1b8", line);
        let _ = stdout.flush();
    }
}

pub fn position_cursor_for_response() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, _)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed) as u16;
        let queued = queued_message_count() as u16;
        let scroll_end = h.saturating_sub(7 + wrap + queued);
        if scroll_end >= 1 {
            print!("\x1b[{};1H", scroll_end);
            let _ = stdout.flush();
        }
    }
}

pub fn setup_context_bar() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, _w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let queued = queued_message_count();
        let scroll_end = (h as usize).saturating_sub(7 + wrap + queued);
        print!("\x1b[1;{}r", scroll_end.max(1));
        clear_bottom_bar(h);
        let _ = stdout.flush();
    }
}

pub fn handle_resize() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let w = u16::max(w, 1);
        INPUT_WRAP_ROWS.store(0, std::sync::atomic::Ordering::Relaxed);
        PREV_QUEUED_COUNT.store(queued_message_count(), std::sync::atomic::Ordering::Relaxed);

        let mut seq = String::new();
        seq.push_str("\x1b7");
        seq.push_str("\x1b[r");
        seq.push_str("\x1b[?25l");
        for r in 1..=h {
            seq.push_str(&format!("\x1b[{};1H\x1b[2K", r));
        }
        let wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let queued = queued_message_count();
        let scroll_end = (h as usize).saturating_sub(7 + wrap + queued);
        seq.push_str(&format!("\x1b[1;{}r", scroll_end.max(1)));
        seq.push_str("\x1b8");
        seq.push_str("\x1b[?25h");
        print!("{}", seq);
        let _ = stdout.flush();
    }
}

pub fn redraw_bottom_bar() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, _w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        clear_bottom_bar(h);
        let _ = stdout.flush();
    }
}

fn clear_bottom_bar(h: u16) {
    let wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed) as u16;
    let queued = queued_message_count() as u16;
    let mut clear_seq = String::new();
    let fixed_rows: Vec<u16> = [h - 1, h - 2, h - 3, h - 4, h - 5, h - 6]
        .into_iter()
        .chain((0..wrap).map(|i| h - 7 - i))
        .chain((0..queued).map(|i| h - 6 - wrap - i))
        .collect();
    for r in &fixed_rows {
        if *r >= 1 {
            clear_seq.push_str(&format!("\x1b[{};1H\x1b[2K", r));
        }
    }
    print!("{}", clear_seq);
}

pub fn render_context_bar(
    started_at: std::time::Instant,
    total_tokens: usize,
    context_limit: usize,
    active_subagents: usize,
    response_state: &std::sync::Mutex<(Option<std::time::Instant>, Option<std::time::Duration>)>,
) {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);

        let cwd_text = std::env::current_dir()
            .ok()
            .map(|p| p.display().to_string())
            .filter(|s| !s.is_empty());
        let cwd_part = if let Some(cwd) = &cwd_text {
            let home = std::env::var("HOME").unwrap_or_default();
            let display = if !home.is_empty() && cwd.starts_with(&home) {
                format!("~{}", &cwd[home.len()..])
            } else {
                cwd.clone()
            };
            let text = display;
            let styled = console::style(&text).true_color(120, 125, 140);
            let visible = text.chars().count();
            (styled.to_string(), visible)
        } else {
            (String::new(), 0)
        };

        let branch_text = std::process::Command::new("git")
            .args(["branch", "--show-current"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let branch_part = if let Some(branch) = &branch_text {
            let text = format!("⎇ {}", branch);
            let styled = console::style(&text).true_color(84, 129, 153);
            let visible = text.chars().count();
            (styled.to_string(), visible)
        } else {
            (String::new(), 0)
        };

        let subagent_part = if active_subagents > 0 {
            let text = if active_subagents > 1 {
                format!("{} agents", active_subagents)
            } else {
                format!("{} agent", active_subagents)
            };
            let styled = console::style(&text).true_color(180, 140, 220);
            let visible = text.chars().count();
            (styled.to_string(), visible)
        } else {
            (String::new(), 0)
        };

        let runtime_text = format_runtime(started_at.elapsed());
        let runtime_styled = console::style(&runtime_text).true_color(120, 125, 140);
        let runtime_visible = runtime_text.chars().count();

        let bar = build_context_bar(total_tokens, context_limit);
        let (right_text, right_visible) = match &bar {
            Some((bt, bv)) => (bt.clone(), *bv),
            None => (String::new(), 0),
        };

        let sep_str = "  ";
        let sep_len = sep_str.chars().count();
        let left_visible = cwd_part.1
            + if cwd_part.1 > 0 { sep_len } else { 0 }
            + branch_part.1
            + if branch_part.1 > 0 { sep_len } else { 0 }
            + subagent_part.1;
        let width = usize::from(w);
        let total_visible = left_visible
            + right_visible
            + if runtime_visible > 0 { sep_len } else { 0 }
            + runtime_visible;

        let bg = "\x1b[48;2;42;44;52m";
        let reset = "\x1b[0m";
        let reapply = |s: &str| s.replace("\x1b[0m", &format!("\x1b[0m{}", bg));
        let sep = "─".repeat(width);
        let sep_styled = format!(
            "{}{}\x1b[0m",
            bg,
            console::style(&sep).true_color(60, 60, 60)
        );
        let top_sep = "═".repeat(width);
        let top_sep_styled = format!(
            "{}{}\x1b[0m",
            bg,
            console::style(&top_sep).true_color(60, 60, 60)
        );

        let msg = last_message_store().lock().unwrap().clone();
        let dim = "\x1b[38;2;120;125;140m";
        let fg = "\x1b[38;2;200;202;210m";

        let (response_started, last_response_duration) =
            *response_state.lock().unwrap_or_else(|e| e.into_inner());
        let timer_str = if let Some(rs) = response_started {
            const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let elapsed_ms = rs.elapsed().as_millis();
            let frame = SPINNER_FRAMES[(elapsed_ms / 120) as usize % SPINNER_FRAMES.len()];
            let text = format!("⏱ {} {} ", frame, format_runtime(rs.elapsed()));
            let hue = ((elapsed_ms / 8) as u32) % 360;
            let (r, g, b) = hsl_to_rgb(hue, 70, 60);
            console::style(&text)
                .true_color(r, g, b)
                .to_string()
                .replace("\x1b[0m", &format!("\x1b[0m{}", bg))
        } else if let Some(dur) = last_response_duration {
            let text = format!("✓ {} ", format_runtime(dur));
            console::style(&text)
                .true_color(120, 200, 120)
                .to_string()
                .replace("\x1b[0m", &format!("\x1b[0m{}", bg))
        } else {
            String::new()
        };
        let timer_visible = if let Some(rs) = response_started {
            const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let elapsed_ms = rs.elapsed().as_millis();
            let frame = SPINNER_FRAMES[(elapsed_ms / 120) as usize % SPINNER_FRAMES.len()];
            format!("⏱ {} {} ", frame, format_runtime(rs.elapsed()))
                .chars()
                .count()
        } else if let Some(dur) = last_response_duration {
            format!("✓ {} ", format_runtime(dur)).chars().count()
        } else {
            0
        };

        let prev_prefix = format!("{}{}›{} ", bg, dim, fg);
        let prev_prefix_len = 2;
        let prev_avail = width.saturating_sub(timer_visible + prev_prefix_len + 1);
        let prev_truncated: String = if msg.is_empty() {
            String::new()
        } else if msg.chars().count() > prev_avail {
            let taken: String = msg.chars().take(prev_avail.saturating_sub(1)).collect();
            format!("{}…", taken)
        } else {
            msg.clone()
        };
        let prev_text_styled: String = if let Some(rs) = response_started {
            let elapsed_ms = rs.elapsed().as_millis();
            let hue = ((elapsed_ms / 8) as u32) % 360;
            let (r, g, b) = hsl_to_rgb(hue, 70, 60);
            console::style(&prev_truncated)
                .true_color(r, g, b)
                .to_string()
                .replace("\x1b[0m", &format!("\x1b[0m{}", bg))
        } else {
            format!("{}{}{}", fg, prev_truncated, reset)
        };
        let prev_visible = timer_visible + prev_prefix_len + prev_truncated.chars().count();
        let prev_pad = " ".repeat(width.saturating_sub(prev_visible));
        let prev_line = format!(
            "{}{}{}{}{}",
            timer_str, prev_prefix, prev_text_styled, prev_pad, reset
        );

        let wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed) as u16;
        let queued = queued_messages_store().lock().unwrap().clone();
        let queued_count = queued.len() as u16;
        let status_row = h - 1;
        let lower_sep_row = h - 2;
        let input_row_val = h - 3 - wrap;
        let upper_sep_row = h - 4 - wrap;
        let prev_row = h - 5 - wrap - queued_count;
        let top_sep_row = h - 6 - wrap - queued_count;

        let queued_yellow = "\x1b[38;2;230;200;120m";
        let mut queued_lines: Vec<(u16, String)> = Vec::new();
        for (i, qmsg) in queued.iter().enumerate() {
            let qrow = prev_row + 1 + i as u16;
            let prefix = format!("{}{}{}.{} ", bg, queued_yellow, i + 1, bg);
            let prefix_visible = format!("{}. ", i + 1).chars().count() + 1;
            let q_avail = width.saturating_sub(prefix_visible + 1);
            let q_truncated: String = if qmsg.chars().count() > q_avail {
                let taken: String = qmsg.chars().take(q_avail.saturating_sub(1)).collect();
                format!("{}…", taken)
            } else {
                qmsg.clone()
            };
            let q_visible = prefix_visible + q_truncated.chars().count();
            let q_pad = " ".repeat(width.saturating_sub(q_visible));
            let q_line = format!(
                "{}{}{}{}{}",
                prefix, queued_yellow, q_truncated, q_pad, reset
            );
            queued_lines.push((qrow, q_line));
        }

        // Build dynamic row list from top to bottom
        let mut rows: Vec<(u16, String)> = Vec::new();
        rows.push((top_sep_row, top_sep_styled.clone()));
        rows.push((prev_row, prev_line.clone()));
        for (r, l) in &queued_lines {
            rows.push((*r, l.clone()));
        }
        rows.push((upper_sep_row, sep_styled.clone()));

        let (mi_provider, mi_model, mi_subagents) = model_info_store().lock().unwrap().clone();
        let model_color = "\x1b[38;2;120;170;230m";
        let server_color = "\x1b[38;2;180;160;220m";
        let mi_subagent_color = "\x1b[38;2;180;140;220m";
        let mi_left = format!(
            "{}{}{}{}::{}{}",
            bg, model_color, mi_model, reset, server_color, mi_provider
        );
        let mi_left = reapply(&mi_left);
        let mi_left_visible = mi_model.chars().count() + 2 + mi_provider.chars().count();
        let mi_subagent_text = if mi_subagents > 0 {
            let label = if mi_subagents > 1 {
                format!("{} agents", mi_subagents)
            } else {
                format!("{} agent", mi_subagents)
            };
            format!("{}{}{}", mi_subagent_color, label, reset)
        } else {
            String::new()
        };
        let mi_subagent_visible = if mi_subagents > 0 {
            if mi_subagents > 1 {
                format!("{} agents", mi_subagents).chars().count()
            } else {
                format!("{} agent", mi_subagents).chars().count()
            }
        } else {
            0
        };
        let mi_sep = if !mi_model.is_empty() {
            format!("{}  {}", reapply(&mi_left), sep_str)
        } else {
            String::new()
        };
        let mi_sep_visible = if !mi_model.is_empty() {
            mi_left_visible + 2
        } else {
            0
        };

        let combined_left_visible = mi_sep_visible + left_visible;
        let combined_total_visible = mi_sep_visible + total_visible + mi_subagent_visible;

        if width >= combined_total_visible + 2 {
            let gap = width - combined_total_visible;
            let line = format!(
                "{}{}{}{}{}{}{}{}{}{}{}{}{}",
                bg,
                mi_sep,
                reapply(&cwd_part.0),
                if cwd_part.1 > 0 { sep_str } else { "" },
                reapply(&branch_part.0),
                if subagent_part.1 > 0 { sep_str } else { "" },
                reapply(&subagent_part.0),
                " ".repeat(gap),
                reapply(&mi_subagent_text),
                reapply(&runtime_styled.to_string()),
                if right_visible > 0 { sep_str } else { "" },
                reapply(&right_text),
                reset
            );
            rows.push((status_row, line));
        } else if width >= combined_left_visible + 2 {
            let pad = " ".repeat(width.saturating_sub(combined_left_visible));
            let line = format!(
                "{}{}{}{}{}{}{}{}{}",
                bg,
                mi_sep,
                reapply(&cwd_part.0),
                if cwd_part.1 > 0 { sep_str } else { "" },
                reapply(&branch_part.0),
                if subagent_part.1 > 0 { sep_str } else { "" },
                reapply(&subagent_part.0),
                pad,
                reset
            );
            rows.push((status_row, line));
        } else {
            let pad = " ".repeat(width);
            rows.push((status_row, format!("{}{}{}", bg, pad, reset)));
        }

        rows.push((lower_sep_row, sep_styled.clone()));

        let input_row = input_row_val;

        let mut output = String::from("\x1b7");
        for (r, content) in &rows {
            output.push_str(&format!("\x1b[{};1H\x1b[2K{}", r, content));
        }
        if response_started.is_some() {
            output.push_str("\x1b8");
        } else {
            let col = INPUT_CURSOR_COL.load(std::sync::atomic::Ordering::Relaxed);
            output.push_str(&format!("\x1b8\x1b[{};{}H\x1b[1 q", input_row, col));
        }
        print!("{}", output);
        let _ = stdout.flush();
    }
}

pub fn render_model_info_bar(provider_name: &str, model_name: &str, active_subagents: usize) {
    *model_info_store().lock().unwrap() = (
        provider_name.to_string(),
        model_name.to_string(),
        active_subagents,
    );
}

fn format_runtime(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{}h{:02}m{:02}s", h, m, s)
    } else if m > 0 {
        format!("{}m{:02}s", m, s)
    } else if s > 0 {
        format!("{}.{:03}s", s, elapsed.subsec_millis())
    } else {
        format!("{}ms", elapsed.as_millis())
    }
}

fn hsl_to_rgb(h: u32, s: u32, l: u32) -> (u8, u8, u8) {
    let h = h % 360;
    let s = s.min(100) as f64 / 100.0;
    let l = l.min(100) as f64 / 100.0;
    let h = h as f64 / 360.0;
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let hue_to_rgb = |t: f64| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let r = hue_to_rgb(h + 1.0 / 3.0);
    let g = hue_to_rgb(h);
    let b = hue_to_rgb(h - 1.0 / 3.0);
    (
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

pub fn terminal_size() -> Option<(u16, u16)> {
    Term::stdout().size_checked()
}

pub fn input_row() -> Option<u16> {
    Term::stdout().size_checked().map(|(h, _)| {
        let h = u16::max(h, 8);
        h - 3
    })
}

pub fn render_input_line(
    buffer: &str,
    cursor: usize,
    queued: usize,
    _response_state: &std::sync::Mutex<(Option<std::time::Instant>, Option<std::time::Duration>)>,
) {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let bg = "\x1b[48;2;42;44;52m";
        let reset = "\x1b[0m";

        let prompt = format!("{}\x1b[38;2;255;206;71m›{} ", bg, bg);
        let queue_tag_visible: usize = 0;
        let queue_tag = String::new();
        let width = usize::from(w);

        let prefix_visible = 2 + queue_tag_visible;
        let buffer_chars: Vec<char> = buffer.chars().collect();
        let buffer_len = buffer_chars.len();

        let first_row_avail = width.saturating_sub(prefix_visible);
        let extra_rows = if buffer_len <= first_row_avail {
            0
        } else {
            let remaining = buffer_len - first_row_avail;
            (remaining + width - 1) / width
        };

        let prev_wrap = INPUT_WRAP_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        let cur_queued = queued_message_count();
        let prev_queued = PREV_QUEUED_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        if extra_rows != prev_wrap || cur_queued != prev_queued {
            INPUT_WRAP_ROWS.store(extra_rows, std::sync::atomic::Ordering::Relaxed);
            PREV_QUEUED_COUNT.store(cur_queued, std::sync::atomic::Ordering::Relaxed);
            let scroll_end = (h as usize).saturating_sub(7 + extra_rows + cur_queued);
            print!("\x1b[1;{}r", scroll_end.max(1));
            for i in 0..(extra_rows.max(prev_wrap)) {
                let r = h - 4 - i as u16;
                if r >= 1 {
                    print!("\x1b[{};1H\x1b[2K", r);
                }
            }
        }

        let input_top_row = h - 3 - extra_rows as u16;

        let chars: Vec<char> = buffer_chars.clone();
        let mut render_rows: Vec<String> = Vec::new();
        let mut idx = 0;
        let mut row_idx = 0;
        while idx < chars.len() {
            let avail = if row_idx == 0 { first_row_avail } else { width };
            let end = (idx + avail).min(chars.len());
            let chunk: String = chars[idx..end].iter().collect();
            render_rows.push(chunk);
            idx = end;
            row_idx += 1;
        }
        if render_rows.is_empty() {
            render_rows.push(String::new());
        }

        let mut output = String::new();
        for (i, chunk) in render_rows.iter().enumerate() {
            let r = input_top_row + i as u16;
            output.push_str(&format!("\x1b[{};1H\x1b[2K", r));
            let padded_chunk = if i == 0 {
                format!("{}{}{}{}", bg, prompt, queue_tag, chunk)
            } else {
                format!("{}{}", bg, chunk)
            };
            let line_visible = if i == 0 {
                prefix_visible + chunk.chars().count()
            } else {
                chunk.chars().count()
            };
            let pad = " ".repeat(width.saturating_sub(line_visible));
            output.push_str(&format!("{}{}{}", padded_chunk, pad, reset));
        }

        let cursor_abs = prefix_visible + cursor;
        let cursor_row_idx = if cursor_abs < first_row_avail {
            0
        } else {
            1 + (cursor_abs - first_row_avail) / width
        };
        let cursor_col = if cursor_row_idx == 0 {
            cursor_abs + 1
        } else {
            (cursor_abs - first_row_avail) % width + 1
        };
        let cursor_row = input_top_row + cursor_row_idx as u16;

        INPUT_CURSOR_COL.store(cursor_col, std::sync::atomic::Ordering::Relaxed);

        output.push_str(&format!("\x1b[{};{}H\x1b[1 q", cursor_row, cursor_col));
        print!("\x1b7{}\x1b8", output);
        let _ = stdout.flush();
    }
}

pub fn clear_input_line() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, _)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let wrap = INPUT_WRAP_ROWS.swap(0, std::sync::atomic::Ordering::Relaxed) as u16;
        let queued = queued_message_count();
        clear_queued_messages();
        PREV_QUEUED_COUNT.store(0, std::sync::atomic::Ordering::Relaxed);
        let scroll_end = (h as usize).saturating_sub(7 + wrap as usize + queued);
        print!("\x1b[1;{}r", scroll_end.max(1));
        let mut clear_seq = String::new();
        for i in 0..=(1 + wrap + queued as u16) {
            let r = h - 3 - i;
            if r >= 1 {
                clear_seq.push_str(&format!("\x1b[{};1H\x1b[2K", r));
            }
        }
        print!("\x1b7{}\x1b[0 q\x1b8", clear_seq);
        let _ = stdout.flush();
    }
}

pub fn teardown_context_bar() {
    let mut stdout = std::io::stdout();
    if !stdout.is_terminal() {
        return;
    }
    if let Some((h, _w)) = Term::stdout().size_checked() {
        if h < 8 {
            return;
        }
        let h = u16::max(h, 8);
        let wrap = INPUT_WRAP_ROWS.swap(0, std::sync::atomic::Ordering::Relaxed) as u16;
        let queued = queued_message_count();
        clear_queued_messages();
        PREV_QUEUED_COUNT.store(0, std::sync::atomic::Ordering::Relaxed);
        let mut clear_seq = String::from("\x1b[r");
        for i in 0..=(5 + wrap + queued as u16) {
            let r = h - 1 - i;
            if r >= 1 {
                clear_seq.push_str(&format!("\x1b[{};1H\x1b[2K", r));
            }
        }
        let _ = writeln!(stdout, "{}\x1b[0 q", clear_seq);
        let _ = stdout.flush();
    }
}

fn build_context_bar(total_tokens: usize, context_limit: usize) -> Option<(String, usize)> {
    if context_limit == 0 {
        return None;
    }
    let pct = (total_tokens as f64 / context_limit as f64 * 100.0).min(100.0) as usize;
    let segments = 20;
    let filled = (pct * segments / 100).min(segments);
    let empty = segments - filled;

    let mut bar = String::new();
    for i in 0..filled {
        let hue = 120 - (i * 120 / segments);
        let (r, g, b) = hsl_to_rgb(hue as u32, 70, 50);
        bar.push_str(&format!("\x1b[38;2;{};{};{}m━\x1b[0m", r, g, b));
    }
    for _ in 0..empty {
        bar.push_str("\x1b[38;5;238m╌\x1b[0m");
    }

    let text = format!(
        " {}% {}/{}k",
        pct,
        total_tokens / 1000,
        context_limit / 1000
    );
    let total_visible = segments + text.chars().count();
    Some((format!("{}{}", bar, text), total_visible))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::env;

    #[test]
    fn recent_lines_accumulate_across_updates() {
        let mut recent_lines = VecDeque::new();
        let mut rendered = String::new();

        for line in ["one", "two", "three", "four"] {
            rendered = update_recent_lines(&mut recent_lines, [line.to_string()], 3);
        }

        assert_eq!(rendered, "two\n  three\n  four");
    }

    #[test]
    fn terminal_line_sanitizer_removes_escape_sequences_and_controls() {
        assert_eq!(
            sanitize_terminal_line(
                "\x1b[31mred\x1b[0m \x1b[2J\x1b[H\
                 \x1b]0;spoofed title\x07\
                 \x1b]52;c;Y2xpcGJvYXJk\x1b\\safe"
            ),
            "red safe"
        );
        assert_eq!(
            sanitize_terminal_line("before\x08after\x07\r\tvisible"),
            "beforeafter\tvisible"
        );
    }

    #[test]
    fn terminal_line_sanitizer_preserves_plain_unicode_text() {
        assert_eq!(
            sanitize_terminal_line("goose 🪿\t日本語"),
            "goose 🪿\t日本語"
        );
    }

    #[test]
    fn formats_subagent_tool_call_names() {
        assert_eq!(
            format_subagent_tool_call_message("subagent_42", "read"),
            "[subagent:42] read"
        );
        assert_eq!(
            format_subagent_tool_call_message("subagent_42", "developer__shell"),
            "[subagent:42] shell | developer"
        );
        assert_eq!(
            format_subagent_tool_call_message("subagent_42", "code_execution__execute_typescript"),
            "[subagent:42] execute_typescript | Code Mode"
        );
        assert_eq!(
            format_subagent_tool_call_message("subagent_42", "calendar__events__list"),
            "[subagent:42] events__list | calendar"
        );
    }

    #[test]
    fn test_short_paths_unchanged() {
        assert_eq!(shorten_path("/usr/bin", false), "/usr/bin");
        assert_eq!(shorten_path("/a/b/c", false), "/a/b/c");
        assert_eq!(shorten_path("file.txt", false), "file.txt");
    }

    #[test]
    fn test_debug_mode_returns_full_path() {
        assert_eq!(
            shorten_path("/very/long/path/that/would/normally/be/shortened", true),
            "/very/long/path/that/would/normally/be/shortened"
        );
    }

    #[test]
    fn test_home_directory_conversion() {
        // Save the current home dir
        let original_home = env::var("HOME").ok();

        // Set a test home directory
        env::set_var("HOME", "/Users/testuser");

        assert_eq!(
            shorten_path("/Users/testuser/documents/file.txt", false),
            "~/documents/file.txt"
        );

        // A path that starts similarly to home but isn't in home
        assert_eq!(
            shorten_path("/Users/testuser2/documents/file.txt", false),
            "/Users/testuser2/documents/file.txt"
        );

        // Restore the original home dir
        if let Some(home) = original_home {
            env::set_var("HOME", home);
        } else {
            env::remove_var("HOME");
        }
    }

    #[test]
    fn test_toggle_full_tool_output() {
        let initial = get_show_full_tool_output();

        let after_first_toggle = toggle_full_tool_output();
        assert_eq!(after_first_toggle, !initial);
        assert_eq!(get_show_full_tool_output(), after_first_toggle);

        let after_second_toggle = toggle_full_tool_output();
        assert_eq!(after_second_toggle, initial);
        assert_eq!(get_show_full_tool_output(), initial);
    }

    #[test]
    fn test_long_path_shortening() {
        assert_eq!(
            shorten_path(
                "/vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv/long/path/with/many/components/file.txt",
                false
            ),
            "/v/l/p/w/m/components/file.txt"
        );
    }

    #[test]
    fn test_get_credits_top_up_url_from_credits_notification() {
        let message = Message::assistant().with_system_notification_with_data(
            SystemNotificationType::CreditsExhausted,
            "Insufficient credits",
            json!({"top_up_url": "https://router.tetrate.ai/billing"}),
        );
        assert_eq!(
            get_credits_top_up_url(&message).as_deref(),
            Some("https://router.tetrate.ai/billing")
        );
    }

    #[test]
    fn test_get_credits_top_up_url_ignores_non_credits_notification() {
        let message = Message::assistant().with_system_notification_with_data(
            SystemNotificationType::InlineMessage,
            "hello",
            json!({"top_up_url": "https://router.tetrate.ai/billing"}),
        );
        assert_eq!(get_credits_top_up_url(&message), None);
    }
}
