use crate::acp::protocol::{SessionUpdate, ToolCallPayload};
use crate::config::{TableMode, Verbosity};
use crate::error::AppError;
use crate::markdown::rich::{
    RICH_MAX_BLOCKS, RICH_MAX_CHARS, chunk_rich_blocks, compile_markdown_to_rich_blocks,
    normalize_html_to_rich_blocks, render_rich_markdown_to_chunks,
};
use crate::markdown::{
    CapturedTable, RenderOptions, escape_html, format_plan_checklist, format_thinking_block,
    format_tokens, format_tool_block,
};
use crate::telegram::api::TelegramApi;
use crate::telegram::types::{
    EditRichMessageParams, InlineKeyboardButton, InlineKeyboardMarkup, InputRichMessage,
    ReplyParameters, SendRichMessageDraftParams, SendRichMessageParams,
};
use lru::LruCache;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ToolState {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub detail: Option<String>,
}

pub struct FinalizedTurn {
    pub plain_summary: String,
    pub primary_message_id: Option<i64>,
    pub sent_message_ids: Vec<i64>,
    pub captured_tables: Vec<CapturedTable>,
}

pub struct TurnStreamer {
    pub thought_text: String,
    pub answer_text: String,
    pub tools: Vec<ToolState>,
    pub plan_entries: Vec<(String, String)>,
    pub usage: Option<(u64, u64)>,
    pub started_at: Instant,
    pub placeholder_msg_id: Option<i64>,
    pub using_draft: bool,
    pub draft_id: Option<i64>,
    last_draft_at: Option<Instant>,
    last_edit_at: Option<Instant>,
    last_hash: u64,
    cooldown_until: Option<Instant>,
}

impl TurnStreamer {
    pub fn new() -> Self {
        Self {
            thought_text: String::new(),
            answer_text: String::new(),
            tools: Vec::new(),
            plan_entries: Vec::new(),
            usage: None,
            started_at: Instant::now(),
            placeholder_msg_id: None,
            using_draft: false,
            draft_id: None,
            last_draft_at: None,
            last_edit_at: None,
            last_hash: 0,
            cooldown_until: None,
        }
    }

    pub async fn start_placeholder(
        &mut self,
        tg: &dyn TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        turn_id: u64,
    ) -> Result<(), AppError> {
        let markup = stop_keyboard(turn_id);
        let reply_parameters = reply_to.map(|message_id| ReplyParameters {
            message_id,
            allow_sending_without_reply: Some(true),
        });
        let msg = tg
            .send_rich_message(SendRichMessageParams {
                chat_id,
                message_thread_id: thread_id,
                reply_parameters,
                rich_message: InputRichMessage::from_html("<p>⏳ <b>Thinking…</b></p>"),
                reply_markup: Some(markup),
            })
            .await?;
        self.placeholder_msg_id = Some(msg.message_id);
        Ok(())
    }

    pub async fn start_streaming(
        &mut self,
        tg: &dyn TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        turn_id: u64,
        try_draft: bool,
    ) -> Result<(), AppError> {
        if try_draft {
            let did = i64::try_from(turn_id).unwrap_or(1).max(1);
            let draft_res = tg
                .send_rich_message_draft(SendRichMessageDraftParams {
                    chat_id,
                    message_thread_id: thread_id,
                    draft_id: did,
                    rich_message: InputRichMessage::from_html(
                        "<tg-thinking>Thinking…</tg-thinking>",
                    ),
                    can_stop: Some(true),
                    keep_on_stop: Some(false),
                })
                .await;
            if draft_res.is_ok() {
                self.using_draft = true;
                self.draft_id = Some(did);
                self.last_draft_at = Some(Instant::now());
                self.placeholder_msg_id = None;
                return Ok(());
            }
        }
        self.using_draft = false;
        self.draft_id = None;
        self.start_placeholder(tg, chat_id, thread_id, reply_to, turn_id)
            .await
    }

    pub fn apply_update(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentThoughtChunk { text } => {
                self.thought_text.push_str(&text);
            }
            SessionUpdate::AgentMessageChunk { text } => {
                self.answer_text.push_str(&text);
            }
            SessionUpdate::ToolCall(tc) => {
                self.upsert_tool(tc);
            }
            SessionUpdate::ToolCallUpdate(tc) => {
                self.upsert_tool(tc);
            }
            SessionUpdate::Plan { entries } => {
                self.plan_entries = entries.into_iter().map(|e| (e.content, e.status)).collect();
            }
            SessionUpdate::UsageUpdate { used, size } => {
                self.usage = Some((used, size));
            }
            _ => {}
        }
    }

    fn upsert_tool(&mut self, tc: ToolCallPayload) {
        let detail = extract_tool_detail(&tc);
        if let Some(existing) = self.tools.iter_mut().find(|t| t.id == tc.tool_call_id) {
            if !tc.title.is_empty() {
                existing.title = tc.title;
            }
            if !tc.kind.is_empty() {
                existing.kind = tc.kind;
            }
            if !tc.status.is_empty() {
                existing.status = tc.status;
            }
            if detail.is_some() {
                existing.detail = detail;
            }
        } else {
            let title = if tc.title.is_empty() {
                if tc.kind.is_empty() {
                    "tool".to_owned()
                } else {
                    tc.kind.clone()
                }
            } else {
                tc.title
            };
            let status = if tc.status.is_empty() {
                "in_progress".to_owned()
            } else {
                tc.status
            };
            self.tools.push(ToolState {
                id: tc.tool_call_id,
                title,
                kind: tc.kind,
                status,
                detail,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn flush_if_due(
        &mut self,
        tg: &dyn TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        verbosity: Verbosity,
        min_interval: Duration,
        draft_interval: Duration,
        turn_id: u64,
    ) {
        let now = Instant::now();
        if self.cooldown_until.is_some_and(|u| now < u) {
            return;
        }
        if self.using_draft
            && let Some(did) = self.draft_id
        {
            let (due, stale_keepalive) = match self.last_draft_at {
                None => (
                    now.duration_since(self.started_at) >= Duration::from_millis(200),
                    false,
                ),
                Some(prev) => {
                    let elapsed = now.duration_since(prev);
                    (
                        elapsed >= draft_interval,
                        elapsed >= Duration::from_secs(20),
                    )
                }
            };
            if !due {
                return;
            }
            let preview = self.build_live_preview_html(verbosity, true);
            let h = hash_str(&preview);
            if h == self.last_hash && !stale_keepalive {
                return;
            }
            let prev_hash = self.last_hash;
            self.last_hash = h;
            let res = tg
                .send_rich_message_draft(SendRichMessageDraftParams {
                    chat_id,
                    message_thread_id: thread_id,
                    draft_id: did,
                    rich_message: InputRichMessage::from_html(preview),
                    can_stop: Some(true),
                    keep_on_stop: Some(false),
                })
                .await;
            self.last_draft_at = Some(Instant::now());
            if let Err(AppError::TelegramApi {
                status: 429,
                retry_after,
                ..
            }) = res
            {
                self.last_hash = prev_hash;
                let wait_secs = retry_after.unwrap_or(5).max(1);
                self.cooldown_until = Some(Instant::now() + Duration::from_secs(wait_secs));
            }
            return;
        }

        let Some(msg_id) = self.placeholder_msg_id else {
            return;
        };
        let due = match self.last_edit_at {
            None => now.duration_since(self.started_at) >= Duration::from_millis(350),
            Some(prev) => now.duration_since(prev) >= min_interval,
        };
        if !due {
            return;
        }

        let preview = self.build_live_preview_html(verbosity, false);
        let h = hash_str(&preview);
        if h == self.last_hash {
            return;
        }
        let prev_hash = self.last_hash;
        self.last_hash = h;

        let res = tg
            .edit_rich_message_preview(EditRichMessageParams {
                chat_id,
                message_id: msg_id,
                rich_message: InputRichMessage::from_html(preview),
                reply_markup: Some(stop_keyboard(turn_id)),
            })
            .await;
        self.last_edit_at = Some(Instant::now());
        if let Err(AppError::TelegramApi {
            status: 429,
            retry_after,
            ..
        }) = res
        {
            self.last_hash = prev_hash;
            let wait_secs = retry_after.unwrap_or(5).max(1);
            self.cooldown_until = Some(Instant::now() + Duration::from_secs(wait_secs));
        }
    }

    fn build_live_preview_html(&self, verbosity: Verbosity, is_draft: bool) -> String {
        let mut parts = Vec::new();

        if verbosity != Verbosity::Low && !self.thought_text.trim().is_empty() {
            let tail = tail_chars(self.thought_text.trim(), 500);
            parts.push(format_thinking_block(&tail, true));
        }

        if !self.plan_entries.is_empty() {
            parts.push(format_plan_checklist(&self.plan_entries));
        }

        if !self.tools.is_empty() {
            if verbosity == Verbosity::Low {
                let done = self
                    .tools
                    .iter()
                    .filter(|t| matches!(t.status.as_str(), "completed" | "done" | "succeeded"))
                    .count();
                parts.push(format!(
                    "<blockquote>⚙️ Tools: {done}/{} completed</blockquote>",
                    self.tools.len()
                ));
            } else {
                let recent: Vec<&ToolState> = self.tools.iter().rev().take(4).collect();
                for t in recent.into_iter().rev() {
                    let detail = if verbosity == Verbosity::High {
                        t.detail.as_deref()
                    } else {
                        None
                    };
                    parts.push(format_tool_block(&t.title, &t.status, detail, true));
                }
            }
        }

        if !self.answer_text.trim().is_empty() {
            let tail_md = tail_markdown_fence_safe(self.answer_text.trim(), 6000);
            let rendered = render_rich_markdown_to_chunks(
                &tail_md,
                &RenderOptions {
                    table_mode: TableMode::Rich,
                    max_box_width: 48,
                    max_utf16: 3950,
                },
            );
            if let Some(last) = rendered.html_chunks.last() {
                parts.push(last.clone());
            }
        } else if parts.is_empty() && !is_draft {
            parts.push("<p>⏳ <b>Thinking…</b></p>".to_owned());
        }

        if is_draft {
            if self.answer_text.trim().is_empty() {
                parts.push("<tg-thinking>Thinking…</tg-thinking>".to_owned());
            } else {
                parts.push("<tg-thinking>Generating…</tg-thinking>".to_owned());
            }
        } else {
            parts.push("<p><i>⏳ Streaming…</i></p>".to_owned());
        }
        let mut blocks = Vec::new();
        for p in parts {
            blocks.extend(normalize_html_to_rich_blocks(&p));
        }
        let safe = chunk_rich_blocks(&blocks, 24_000, 300);
        safe.into_iter()
            .next()
            .unwrap_or_else(|| "<p>⏳ <b>Thinking…</b></p>".to_owned())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finalize(
        &mut self,
        tg: &dyn TelegramApi,
        chat_id: i64,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
        render_opts: &RenderOptions,
        verbosity: Verbosity,
        model_with_effort: &str,
        mode_label: &str,
        stop_reason: &str,
        table_cache: &Arc<Mutex<LruCache<String, CapturedTable>>>,
        enable_png_button: bool,
    ) -> Result<FinalizedTurn, AppError> {
        let mut sections = Vec::new();

        if verbosity != Verbosity::Low && !self.thought_text.trim().is_empty() {
            let max_thought = if verbosity == Verbosity::High {
                2500
            } else {
                900
            };
            let trimmed = tail_chars(self.thought_text.trim(), max_thought);
            sections.push(format_thinking_block(&trimmed, true));
        }

        if !self.plan_entries.is_empty() {
            sections.push(format_plan_checklist(&self.plan_entries));
        }

        if verbosity != Verbosity::Low && !self.tools.is_empty() {
            let tool_limit = if verbosity == Verbosity::High { 20 } else { 8 };
            let start = self.tools.len().saturating_sub(tool_limit);
            let mut summary_lines = Vec::new();
            for t in &self.tools[start..] {
                if verbosity == Verbosity::High {
                    sections.push(format_tool_block(
                        &t.title,
                        &t.status,
                        t.detail.as_deref(),
                        true,
                    ));
                } else {
                    let icon = match t.status.to_ascii_lowercase().as_str() {
                        "completed" | "done" | "succeeded" => "✅",
                        "failed" | "error" => "❌",
                        "cancelled" | "canceled" => "⏹",
                        _ => "⚙️",
                    };
                    summary_lines.push(format!("{icon} {}", escape_html(&t.title)));
                }
            }
            if !summary_lines.is_empty() {
                sections.push(format!(
                    "<blockquote expandable>⚙️ <b>Tools ({})</b>\n{}</blockquote>",
                    self.tools.len(),
                    summary_lines.join("\n")
                ));
            }
        }

        let answer_trimmed = self.answer_text.trim();
        let (answer_blocks, captured_tables) = if answer_trimmed.is_empty() {
            compile_markdown_to_rich_blocks("*(No text output)*", render_opts)
        } else {
            compile_markdown_to_rich_blocks(answer_trimmed, render_opts)
        };

        let mut all_blocks = Vec::new();
        for s in sections {
            all_blocks.extend(normalize_html_to_rich_blocks(&s));
        }
        all_blocks.extend(answer_blocks);

        let elapsed = self.started_at.elapsed().as_secs_f32();
        let status_icon = if stop_reason == "cancelled" {
            "⏹"
        } else {
            "✓"
        };
        let (ctx_part, high_ctx) = match self.usage {
            Some((used, size)) if size > 0 => {
                let is_high = used.saturating_mul(100) / size >= 80;
                let warn_suffix = if is_high {
                    " · ⚠️ high ctx (/compact)"
                } else {
                    ""
                };
                (
                    format!(
                        " · {}/{} ctx{}",
                        format_tokens(used),
                        format_tokens(size),
                        warn_suffix
                    ),
                    is_high,
                )
            }
            _ => (String::new(), false),
        };
        let tool_part = if verbosity == Verbosity::Low && !self.tools.is_empty() {
            format!(" · {} tools", self.tools.len())
        } else {
            String::new()
        };
        let footer = format!(
            "<footer>{status_icon} {elapsed:.1}s{ctx_part}{tool_part} · {} · {}</footer>",
            escape_html(model_with_effort),
            escape_html(mode_label)
        );
        all_blocks.push(footer);

        let chunks = chunk_rich_blocks(&all_blocks, RICH_MAX_CHARS, RICH_MAX_BLOCKS);
        let chunks = if chunks.is_empty() {
            vec!["<footer>✓ Done</footer>".to_owned()]
        } else {
            chunks
        };

        if !captured_tables.is_empty() {
            let mut cache = table_cache.lock().await;
            for t in &captured_tables {
                cache.put(t.id.clone(), t.clone());
            }
        }

        let mut tail_rows = Vec::new();
        if enable_png_button
            && !render_opts.table_mode.uses_rich_tables()
            && render_opts.table_mode != TableMode::Image
            && !captured_tables.is_empty()
        {
            let buttons: Vec<InlineKeyboardButton> = captured_tables
                .iter()
                .take(4)
                .enumerate()
                .map(|(i, t)| {
                    let label = if captured_tables.len() == 1 {
                        "🖼 Table PNG".to_owned()
                    } else {
                        format!("🖼 Table #{} PNG", i + 1)
                    };
                    InlineKeyboardButton::callback(label, format!("cb:tbl:{}", t.id))
                })
                .collect();
            tail_rows.push(buttons);
        }
        if high_ctx {
            tail_rows.push(vec![InlineKeyboardButton::callback(
                "🗜 Compact Context",
                "cb:compact",
            )]);
        }
        let tail_markup = if tail_rows.is_empty() {
            None
        } else {
            Some(InlineKeyboardMarkup {
                inline_keyboard: tail_rows,
            })
        };

        let reply_parameters = reply_to.map(|message_id| ReplyParameters {
            message_id,
            allow_sending_without_reply: Some(true),
        });
        let last_idx = chunks.len() - 1;
        let mut primary_message_id = self.placeholder_msg_id;
        let mut sent_message_ids = Vec::new();

        for (idx, chunk) in chunks.into_iter().enumerate() {
            let markup = if idx == last_idx {
                tail_markup.clone()
            } else {
                None
            };
            if idx == 0
                && let Some(msg_id) = self.placeholder_msg_id
            {
                let edit_res = tg
                    .edit_rich_message(EditRichMessageParams {
                        chat_id,
                        message_id: msg_id,
                        rich_message: InputRichMessage::from_html(chunk.clone()),
                        reply_markup: markup.clone(),
                    })
                    .await;
                if edit_res.is_ok() {
                    sent_message_ids.push(msg_id);
                    continue;
                }
            }
            let sent = tg
                .send_rich_message(SendRichMessageParams {
                    chat_id,
                    message_thread_id: thread_id,
                    reply_parameters: reply_parameters.clone(),
                    rich_message: InputRichMessage::from_html(chunk),
                    reply_markup: markup,
                })
                .await?;
            if idx == 0 {
                if let Some(old_pid) = self.placeholder_msg_id {
                    let _ = tg.delete_message(chat_id, old_pid).await;
                }
                primary_message_id = Some(sent.message_id);
            }
            sent_message_ids.push(sent.message_id);
        }

        #[cfg(feature = "table-image")]
        if render_opts.table_mode == TableMode::Image && !captured_tables.is_empty() {
            for (i, t) in captured_tables.iter().take(4).enumerate() {
                if let Ok(png) = crate::markdown::table_image::render_table_png(t) {
                    let fname = format!("table_{}.png", i + 1);
                    let cap = format!("🖼 Table #{}", i + 1);
                    if let Ok(photo_msg) = tg
                        .send_photo(
                            chat_id,
                            thread_id,
                            primary_message_id,
                            &fname,
                            png,
                            Some(&cap),
                            None,
                        )
                        .await
                    {
                        sent_message_ids.push(photo_msg.message_id);
                    }
                }
            }
        }

        Ok(FinalizedTurn {
            plain_summary: answer_trimmed.to_owned(),
            primary_message_id,
            sent_message_ids,
            captured_tables,
        })
    }
}

impl Default for TurnStreamer {
    fn default() -> Self {
        Self::new()
    }
}

fn stop_keyboard(turn_id: u64) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup {
        inline_keyboard: vec![vec![InlineKeyboardButton::callback(
            "⏹ Stop",
            format!("cb:cancel:{turn_id}"),
        )]],
    }
}

fn extract_tool_detail(tc: &ToolCallPayload) -> Option<String> {
    if let Some(out) = &tc.raw_output {
        let s = compact_json_value(out, 600);
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(inp) = &tc.raw_input {
        let s = compact_json_value(inp, 400);
        if !s.is_empty() {
            return Some(s);
        }
    }
    if let Some(content) = &tc.content {
        let s = compact_json_value(content, 500);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn compact_json_value(v: &Value, max_chars: usize) -> String {
    let raw = match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "[]" {
        return String::new();
    }
    tail_chars(trimmed, max_chars)
}

pub fn tail_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let skip = count - max_chars;
    let cut_byte = s
        .char_indices()
        .nth(skip)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len());
    let boundary = advance_to_word_boundary(s, cut_byte);
    let tail = s[boundary..].trim_start();
    if tail.is_empty() {
        format!("…{}", s[cut_byte..].trim_start())
    } else {
        format!("…{tail}")
    }
}

pub fn tail_markdown_fence_safe(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let skip = count - max_chars;
    let cut_byte = s
        .char_indices()
        .nth(skip)
        .map(|(idx, _)| idx)
        .unwrap_or(s.len());
    let mut boundary = advance_to_word_boundary(s, cut_byte);

    let mut active_fence: Option<(char, usize, String)> = None;
    let mut boundary_fence: Option<(char, usize, String)> = None;
    let mut offset = 0usize;
    for line in s.split_inclusive('\n') {
        let line_end = offset + line.len();
        let trimmed = line.trim_end_matches(['\r', '\n']).trim_start();
        if boundary >= offset && boundary < line_end {
            if active_fence.is_none() && parse_fence_open(trimmed).is_some() {
                boundary = offset;
            }
            boundary_fence = active_fence.clone();
            break;
        }
        match &active_fence {
            None => {
                if let Some((ch, len, header)) = parse_fence_open(trimmed) {
                    active_fence = Some((ch, len, header));
                }
            }
            Some((f_ch, f_len, _)) => {
                if is_fence_close(trimmed, *f_ch, *f_len) {
                    active_fence = None;
                }
            }
        }
        offset = line_end;
    }

    if let Some((f_ch, f_len, header)) = boundary_fence {
        let rest = &s[boundary..];
        let first_line_end = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
        let first_trimmed = rest[..first_line_end]
            .trim_end_matches(['\r', '\n'])
            .trim_start();
        if is_fence_close(first_trimmed, f_ch, f_len) {
            let after = rest[first_line_end..].trim_start_matches(['\r', '\n']);
            return format!("…\n{after}");
        }
        let body = rest.trim_start_matches(['\r', '\n']);
        format!("…\n{header}\n{body}")
    } else {
        let tail = s[boundary..].trim_start();
        if tail.is_empty() {
            format!("…{}", s[cut_byte..].trim_start())
        } else {
            format!("…{tail}")
        }
    }
}

fn advance_to_word_boundary(s: &str, cut_byte: usize) -> usize {
    if cut_byte == 0 || cut_byte >= s.len() {
        return cut_byte.min(s.len());
    }
    if s[..cut_byte]
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace)
    {
        return cut_byte;
    }
    for (chars_seen, (rel, ch)) in s[cut_byte..].char_indices().enumerate() {
        if ch.is_whitespace() {
            return cut_byte + rel;
        }
        if chars_seen >= 40 || rel >= 80 {
            break;
        }
    }
    cut_byte
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == first).count();
    if len < 3 {
        return None;
    }
    let info = &trimmed[len * first.len_utf8()..];
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, len, trimmed.to_owned()))
}

fn is_fence_close(trimmed: &str, f_ch: char, f_len: usize) -> bool {
    let len = trimmed.chars().take_while(|&c| c == f_ch).count();
    if len < f_len {
        return false;
    }
    trimmed[len * f_ch.len_utf8()..].trim().is_empty()
}

fn hash_str(s: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}
