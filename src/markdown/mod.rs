pub mod chunker;
pub mod compiler;
pub mod rich;
pub mod table;
#[cfg(feature = "table-image")]
pub mod table_image;

use crate::config::TableMode;
pub use table::{CapturedTable, TableAlignment};

#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub table_mode: TableMode,
    pub max_box_width: usize,
    pub max_utf16: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            table_mode: TableMode::Auto,
            max_box_width: 48,
            max_utf16: 3950,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderedOutput {
    pub html_chunks: Vec<String>,
    pub tables: Vec<CapturedTable>,
}

pub fn render_markdown_to_telegram(md: &str, opts: &RenderOptions) -> RenderedOutput {
    let (raw_html, tables) = compiler::compile_to_raw_html(md, opts);
    let html_chunks = chunker::chunk_telegram_html(&raw_html, opts.max_utf16);
    RenderedOutput {
        html_chunks,
        tables,
    }
}

pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            continue;
        }
        if ch == '>' && in_tag {
            in_tag = false;
            continue;
        }
        if !in_tag {
            out.push(ch);
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

pub fn format_thinking_block(text: &str, expandable: bool) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tag = if expandable {
        "<blockquote expandable>"
    } else {
        "<blockquote>"
    };
    format!(
        "{tag}💭 <b>Thinking</b>\n{}</blockquote>",
        escape_html(trimmed)
    )
}

pub fn format_tool_block(
    title: &str,
    status: &str,
    detail: Option<&str>,
    expandable: bool,
) -> String {
    let icon = match status.to_ascii_lowercase().as_str() {
        "completed" | "done" | "succeeded" => "✅",
        "failed" | "error" => "❌",
        "cancelled" | "canceled" => "⏹",
        "pending" | "in_progress" | "running" => "🔄",
        _ => "⚙️",
    };
    let head = format!("{icon} <b>{}</b>", escape_html(title));
    match detail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(body) => {
            let tag = if expandable {
                "<blockquote expandable>"
            } else {
                "<blockquote>"
            };
            format!(
                "{tag}{head}\n<code>{}</code></blockquote>",
                escape_html(body)
            )
        }
        None => format!("<blockquote>{head}</blockquote>"),
    }
}

pub fn format_plan_checklist(entries: &[(String, String)]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(entries.len() + 1);
    lines.push("📋 <b>Plan</b>".to_owned());
    for (content, status) in entries {
        let icon = match status.to_ascii_lowercase().as_str() {
            "completed" | "done" => "✅",
            "in_progress" | "active" => "🔄",
            "failed" | "cancelled" => "❌",
            _ => "⬜",
        };
        lines.push(format!("{icon} {}", escape_html(content)));
    }
    format!("<blockquote>{}</blockquote>", lines.join("\n"))
}

pub fn format_context_bar(used: u64, size: u64) -> String {
    if size == 0 {
        return "<code>[░░░░░░░░░░░░░░░░]</code> 0 / 0 tokens".to_owned();
    }
    let ratio = (used as f64 / size as f64).clamp(0.0, 1.0);
    let total_blocks = 16usize;
    let filled = (ratio * total_blocks as f64).round() as usize;
    let empty = total_blocks.saturating_sub(filled);
    let bar = format!("{}{}", "▓".repeat(filled), "░".repeat(empty));
    let pct = ratio * 100.0;
    format!(
        "<code>[{bar}]</code> <b>{pct:.1}%</b> ({} / {} tokens)",
        format_tokens(used),
        format_tokens(size)
    )
}

pub fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.2}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}
