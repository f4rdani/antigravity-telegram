use crate::markdown::RenderOptions;
use crate::markdown::escape_html;
use crate::markdown::table::{CapturedTable, TableAlignment, render_table};
use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};

#[derive(Debug, Clone)]
enum ListKind {
    Unordered,
    Ordered(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailsKind {
    ExpandableQuote,
    Spoiler,
}

struct TableBuilder {
    alignments: Vec<TableAlignment>,
    headers_plain: Vec<String>,
    headers_html: Vec<String>,
    rows_plain: Vec<Vec<String>>,
    rows_html: Vec<Vec<String>>,
    in_head: bool,
    cur_row_plain: Vec<String>,
    cur_row_html: Vec<String>,
    cur_cell_plain: String,
    cur_cell_html: String,
}

impl TableBuilder {
    fn new(alignments: Vec<Alignment>) -> Self {
        let mapped = alignments
            .into_iter()
            .map(|a| match a {
                Alignment::Center => TableAlignment::Center,
                Alignment::Right => TableAlignment::Right,
                Alignment::None | Alignment::Left => TableAlignment::Left,
            })
            .collect();
        Self {
            alignments: mapped,
            headers_plain: Vec::new(),
            headers_html: Vec::new(),
            rows_plain: Vec::new(),
            rows_html: Vec::new(),
            in_head: false,
            cur_row_plain: Vec::new(),
            cur_row_html: Vec::new(),
            cur_cell_plain: String::new(),
            cur_cell_html: String::new(),
        }
    }
}

pub fn compile_to_raw_html(md: &str, opts: &RenderOptions) -> (String, Vec<CapturedTable>) {
    let parser_opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM
        | Options::ENABLE_FOOTNOTES;
    let parser = Parser::new_ext(md, parser_opts);

    let mut out = String::with_capacity(md.len() + 64);
    let mut tables = Vec::new();
    let mut list_stack: Vec<ListKind> = Vec::new();
    let mut in_code_block = false;
    let mut code_buf = String::new();
    let mut code_lang = String::new();
    let mut blockquote_depth = 0usize;
    let mut details_stack: Vec<DetailsKind> = Vec::new();
    let mut summary_open = false;
    let mut link_stack: Vec<bool> = Vec::new();
    let mut active_table: Option<TableBuilder> = None;
    let mut in_table_cell = false;
    let mut spoiler_open = false;
    let mut item_needs_bullet = false;
    let mut heading_level: Option<HeadingLevel> = None;

    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    if !in_table_cell && list_stack.is_empty() && blockquote_depth == 0 {
                        ensure_block_sep(&mut out);
                    }
                }
                Tag::Heading { level, .. } => {
                    ensure_block_sep(&mut out);
                    heading_level = Some(level);
                    match level {
                        HeadingLevel::H1 | HeadingLevel::H2 => out.push_str("<b><u>"),
                        _ => out.push_str("<b>"),
                    }
                }
                Tag::BlockQuote(kind) => {
                    if blockquote_depth == 0 {
                        ensure_block_sep(&mut out);
                        out.push_str("<blockquote>");
                    } else if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    blockquote_depth += 1;
                    if let Some(k) = kind {
                        let label = match k {
                            BlockQuoteKind::Note => "ℹ️ <b>Note</b>\n",
                            BlockQuoteKind::Tip => "💡 <b>Tip</b>\n",
                            BlockQuoteKind::Important => "❗ <b>Important</b>\n",
                            BlockQuoteKind::Warning => "⚠️ <b>Warning</b>\n",
                            BlockQuoteKind::Caution => "🚨 <b>Caution</b>\n",
                        };
                        out.push_str(label);
                    }
                }
                Tag::CodeBlock(kind) => {
                    ensure_block_sep(&mut out);
                    in_code_block = true;
                    code_buf.clear();
                    code_lang = match kind {
                        CodeBlockKind::Fenced(lang) => lang
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'))
                            .collect(),
                        CodeBlockKind::Indented => String::new(),
                    };
                }
                Tag::List(start) => {
                    if list_stack.is_empty() && blockquote_depth == 0 {
                        ensure_block_sep(&mut out);
                    } else if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    match start {
                        Some(n) => list_stack.push(ListKind::Ordered(n)),
                        None => list_stack.push(ListKind::Unordered),
                    }
                }
                Tag::Item => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                    out.push_str(&indent);
                    if let Some(top) = list_stack.last_mut() {
                        match top {
                            ListKind::Unordered => out.push_str("• "),
                            ListKind::Ordered(n) => {
                                out.push_str(&format!("{n}. "));
                                *n += 1;
                            }
                        }
                    }
                    item_needs_bullet = true;
                }
                Tag::Emphasis => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("<i>");
                        }
                    } else {
                        out.push_str("<i>");
                    }
                }
                Tag::Strong => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("<b>");
                        }
                    } else {
                        out.push_str("<b>");
                    }
                }
                Tag::Strikethrough => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("<s>");
                        }
                    } else {
                        out.push_str("<s>");
                    }
                }
                Tag::Link { dest_url, .. } => {
                    let safe = is_safe_url(&dest_url);
                    link_stack.push(safe);
                    if safe {
                        let open = format!("<a href=\"{}\">", escape_html(&dest_url));
                        if in_table_cell {
                            if let Some(tbl) = &mut active_table {
                                tbl.cur_cell_html.push_str(&open);
                            }
                        } else {
                            out.push_str(&open);
                        }
                    }
                }
                Tag::Image { dest_url, .. } => {
                    let safe = is_safe_url(&dest_url);
                    link_stack.push(safe);
                    if safe {
                        let open = format!("<a href=\"{}\">🖼 ", escape_html(&dest_url));
                        if in_table_cell {
                            if let Some(tbl) = &mut active_table {
                                tbl.cur_cell_html.push_str(&open);
                            }
                        } else {
                            out.push_str(&open);
                        }
                    }
                }
                Tag::Table(alignments) => {
                    ensure_block_sep(&mut out);
                    active_table = Some(TableBuilder::new(alignments));
                }
                Tag::TableHead => {
                    if let Some(tbl) = &mut active_table {
                        tbl.in_head = true;
                        tbl.cur_row_plain.clear();
                        tbl.cur_row_html.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(tbl) = &mut active_table {
                        tbl.in_head = false;
                        tbl.cur_row_plain.clear();
                        tbl.cur_row_html.clear();
                    }
                }
                Tag::TableCell => {
                    in_table_cell = true;
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.clear();
                        tbl.cur_cell_html.clear();
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Paragraph => {
                    if !in_table_cell && !list_stack.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    item_needs_bullet = false;
                }
                TagEnd::Heading(_) => {
                    if let Some(lvl) = heading_level.take() {
                        match lvl {
                            HeadingLevel::H1 | HeadingLevel::H2 => out.push_str("</u></b>\n"),
                            _ => out.push_str("</b>\n"),
                        }
                    }
                }
                TagEnd::BlockQuote(_) => {
                    blockquote_depth = blockquote_depth.saturating_sub(1);
                    if blockquote_depth == 0 {
                        while out.ends_with('\n') {
                            out.pop();
                        }
                        out.push_str("</blockquote>\n");
                    } else if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                TagEnd::CodeBlock => {
                    in_code_block = false;
                    let body = code_buf.trim_end_matches('\n');
                    if code_lang.is_empty() {
                        out.push_str(&format!("<pre>{}</pre>\n", escape_html(body)));
                    } else {
                        out.push_str(&format!(
                            "<pre><code class=\"language-{}\">{}</code></pre>\n",
                            escape_html(&code_lang),
                            escape_html(body)
                        ));
                    }
                    code_buf.clear();
                    code_lang.clear();
                }
                TagEnd::List(_) => {
                    list_stack.pop();
                    if list_stack.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                TagEnd::Item => {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                    item_needs_bullet = false;
                }
                TagEnd::Emphasis => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("</i>");
                        }
                    } else {
                        out.push_str("</i>");
                    }
                }
                TagEnd::Strong => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("</b>");
                        }
                    } else {
                        out.push_str("</b>");
                    }
                }
                TagEnd::Strikethrough => {
                    if in_table_cell {
                        if let Some(tbl) = &mut active_table {
                            tbl.cur_cell_html.push_str("</s>");
                        }
                    } else {
                        out.push_str("</s>");
                    }
                }
                TagEnd::Link | TagEnd::Image => {
                    if link_stack.pop().unwrap_or(false) {
                        if in_table_cell {
                            if let Some(tbl) = &mut active_table {
                                tbl.cur_cell_html.push_str("</a>");
                            }
                        } else {
                            out.push_str("</a>");
                        }
                    }
                }
                TagEnd::TableCell => {
                    in_table_cell = false;
                    if let Some(tbl) = &mut active_table {
                        let plain = std::mem::take(&mut tbl.cur_cell_plain);
                        let html = std::mem::take(&mut tbl.cur_cell_html);
                        tbl.cur_row_plain.push(plain);
                        tbl.cur_row_html.push(html);
                    }
                }
                TagEnd::TableHead => {
                    if let Some(tbl) = &mut active_table {
                        tbl.headers_plain = std::mem::take(&mut tbl.cur_row_plain);
                        tbl.headers_html = std::mem::take(&mut tbl.cur_row_html);
                        tbl.in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(tbl) = &mut active_table {
                        if tbl.in_head {
                            tbl.headers_plain = std::mem::take(&mut tbl.cur_row_plain);
                            tbl.headers_html = std::mem::take(&mut tbl.cur_row_html);
                        } else {
                            let rp = std::mem::take(&mut tbl.cur_row_plain);
                            let rh = std::mem::take(&mut tbl.cur_row_html);
                            tbl.rows_plain.push(rp);
                            tbl.rows_html.push(rh);
                        }
                    }
                }
                TagEnd::Table => {
                    if let Some(tbl) = active_table.take() {
                        let captured = CapturedTable::new(
                            tbl.headers_plain,
                            tbl.headers_html,
                            tbl.alignments,
                            tbl.rows_plain,
                            tbl.rows_html,
                        );
                        let rendered = render_table(&captured, opts.table_mode, opts.max_box_width);
                        out.push_str(&rendered);
                        out.push('\n');
                        tables.push(captured);
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if in_code_block {
                    code_buf.push_str(&text);
                } else if in_table_cell {
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.push_str(&text);
                        tbl.cur_cell_html.push_str(&escape_html(&text));
                    }
                } else {
                    item_needs_bullet = false;
                    push_text_with_spoilers(&text, &mut out, &mut spoiler_open);
                }
            }
            Event::Code(code) => {
                if in_table_cell {
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.push_str(&code);
                        tbl.cur_cell_html
                            .push_str(&format!("<code>{}</code>", escape_html(&code)));
                    }
                } else {
                    item_needs_bullet = false;
                    out.push_str(&format!("<code>{}</code>", escape_html(&code)));
                }
            }
            Event::SoftBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else if in_table_cell {
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.push(' ');
                        tbl.cur_cell_html.push(' ');
                    }
                } else if !item_needs_bullet {
                    out.push('\n');
                }
            }
            Event::HardBreak => {
                if in_code_block {
                    code_buf.push('\n');
                } else if in_table_cell {
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.push(' ');
                        tbl.cur_cell_html.push(' ');
                    }
                } else {
                    out.push('\n');
                }
            }
            Event::Rule => {
                ensure_block_sep(&mut out);
                out.push_str("──────────\n");
            }
            Event::TaskListMarker(checked) => {
                let marker = if checked { "☑️ " } else { "☐ " };
                if out.ends_with("• ") {
                    out.truncate(out.len() - "• ".len());
                }
                out.push_str(marker);
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if in_code_block {
                    code_buf.push_str(&html);
                } else if in_table_cell {
                    if let Some(tbl) = &mut active_table {
                        tbl.cur_cell_plain.push_str(&html);
                        tbl.cur_cell_html.push_str(&escape_html(&html));
                    }
                } else {
                    push_html_with_details(
                        &html,
                        &mut out,
                        &mut blockquote_depth,
                        &mut details_stack,
                        &mut summary_open,
                    );
                }
            }
            Event::FootnoteReference(name) => {
                out.push_str(&format!("<code>[{}]</code>", escape_html(&name)));
            }
            Event::InlineMath(m) | Event::DisplayMath(m) => {
                out.push_str(&format!("<code>{}</code>", escape_html(&m)));
            }
        }
    }

    if summary_open {
        out.push_str("</b>");
    }
    if spoiler_open {
        out.push_str("</tg-spoiler>");
    }
    while let Some(kind) = details_stack.pop() {
        while out.ends_with('\n') {
            out.pop();
        }
        match kind {
            DetailsKind::ExpandableQuote => {
                blockquote_depth = blockquote_depth.saturating_sub(1);
                out.push_str("</blockquote>");
            }
            DetailsKind::Spoiler => {
                out.push_str("</tg-spoiler>");
            }
        }
    }

    (out.trim().to_owned(), tables)
}

fn ensure_block_sep(out: &mut String) {
    if out.is_empty() {
        return;
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn is_safe_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("tg://")
        || lower.starts_with("mailto:")
}

fn push_html_with_details(
    html: &str,
    out: &mut String,
    blockquote_depth: &mut usize,
    details_stack: &mut Vec<DetailsKind>,
    summary_open: &mut bool,
) {
    let mut i = 0usize;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        let Some(rel_lt) = html[i..].find('<') else {
            push_escaped_details_text(&html[i..], out, details_stack);
            break;
        };
        if rel_lt > 0 {
            push_escaped_details_text(&html[i..i + rel_lt], out, details_stack);
        }
        let tag_start = i + rel_lt;
        let Some(rel_gt) = html[tag_start..].find('>') else {
            push_escaped_details_text(&html[tag_start..], out, details_stack);
            break;
        };
        let tag_end = tag_start + rel_gt + 1;
        let raw_tag = &html[tag_start..tag_end];
        let tag_name = parse_html_tag_name(raw_tag);
        match tag_name.as_deref() {
            Some("details") => {
                if *blockquote_depth == 0 {
                    ensure_block_sep(out);
                    out.push_str("<blockquote expandable>");
                    *blockquote_depth += 1;
                    details_stack.push(DetailsKind::ExpandableQuote);
                } else {
                    if !out.is_empty() && !out.ends_with('\n') && !out.ends_with('>') {
                        out.push('\n');
                    }
                    out.push_str("<tg-spoiler>");
                    details_stack.push(DetailsKind::Spoiler);
                }
            }
            Some("/details") => {
                if *summary_open {
                    out.push_str("</b>");
                    *summary_open = false;
                }
                if let Some(kind) = details_stack.pop() {
                    while out.ends_with('\n') {
                        out.pop();
                    }
                    match kind {
                        DetailsKind::ExpandableQuote => {
                            *blockquote_depth = blockquote_depth.saturating_sub(1);
                            out.push_str("</blockquote>\n");
                        }
                        DetailsKind::Spoiler => {
                            out.push_str("</tg-spoiler>");
                        }
                    }
                }
            }
            Some("summary") => {
                if !*summary_open {
                    out.push_str("<b>");
                    *summary_open = true;
                }
            }
            Some("/summary") => {
                if *summary_open {
                    out.push_str("</b>\n");
                    *summary_open = false;
                }
            }
            _ => {
                out.push_str(&escape_html(raw_tag));
            }
        }
        i = tag_end;
    }
}

fn push_escaped_details_text(chunk: &str, out: &mut String, details_stack: &[DetailsKind]) {
    if details_stack.is_empty() {
        out.push_str(&escape_html(chunk));
        return;
    }
    let trimmed = if out.ends_with('>') || out.ends_with('\n') {
        chunk.trim_start_matches(['\r', '\n'])
    } else {
        chunk
    };
    out.push_str(&escape_html(trimmed));
}

fn parse_html_tag_name(raw_tag: &str) -> Option<String> {
    let inner = raw_tag.strip_prefix('<')?.strip_suffix('>')?.trim();
    let token = inner
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()?;
    if inner.starts_with('/') {
        let name = inner.trim_start_matches('/').split_whitespace().next()?;
        Some(format!("/{}", name.to_ascii_lowercase()))
    } else {
        Some(token.to_ascii_lowercase())
    }
}

fn push_text_with_spoilers(text: &str, out: &mut String, spoiler_open: &mut bool) {
    let mut rest = text;
    while let Some(pos) = rest.find("||") {
        out.push_str(&escape_html(&rest[..pos]));
        if *spoiler_open {
            out.push_str("</tg-spoiler>");
            *spoiler_open = false;
        } else {
            out.push_str("<tg-spoiler>");
            *spoiler_open = true;
        }
        rest = &rest[pos + 2..];
    }
    out.push_str(&escape_html(rest));
}
