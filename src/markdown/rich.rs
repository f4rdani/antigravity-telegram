use crate::config::TableMode;
use crate::markdown::table::{CapturedTable, TableAlignment, render_box_table, render_card_table};
use crate::markdown::{RenderOptions, RenderedOutput, escape_html};
use pulldown_cmark::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};

struct RichTableBuilder {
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

impl RichTableBuilder {
    fn new(alignments: Vec<pulldown_cmark::Alignment>) -> Self {
        Self {
            alignments: alignments
                .into_iter()
                .map(|a| match a {
                    pulldown_cmark::Alignment::Center => TableAlignment::Center,
                    pulldown_cmark::Alignment::Right => TableAlignment::Right,
                    _ => TableAlignment::Left,
                })
                .collect(),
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

struct ListFrame {
    ordered: bool,
    tag_open: String,
    items: Vec<String>,
    cur_item: Option<String>,
}

struct RichImageCapture {
    url: String,
    safe: bool,
    alt: String,
}

struct RichCompiler {
    table_mode: TableMode,
    max_box_width: usize,
    blocks: Vec<String>,
    tables: Vec<CapturedTable>,
    list_stack: Vec<ListFrame>,
    in_code_block: bool,
    code_buf: String,
    code_lang: String,
    blockquote_depth: usize,
    blockquote_buf: String,
    blockquote_need_sep: bool,
    details_depth: usize,
    details_buf: String,
    summary_open: bool,
    para_buf: String,
    in_paragraph: bool,
    heading_level: Option<u8>,
    heading_buf: String,
    link_stack: Vec<bool>,
    active_table: Option<RichTableBuilder>,
    in_table_cell: bool,
    image_capture: Option<RichImageCapture>,
    spoiler_open: bool,
}

impl RichCompiler {
    fn new(table_mode: TableMode, max_box_width: usize) -> Self {
        Self {
            table_mode,
            max_box_width,
            blocks: Vec::new(),
            tables: Vec::new(),
            list_stack: Vec::new(),
            in_code_block: false,
            code_buf: String::new(),
            code_lang: String::new(),
            blockquote_depth: 0,
            blockquote_buf: String::new(),
            blockquote_need_sep: false,
            details_depth: 0,
            details_buf: String::new(),
            summary_open: false,
            para_buf: String::new(),
            in_paragraph: false,
            heading_level: None,
            heading_buf: String::new(),
            link_stack: Vec::new(),
            active_table: None,
            in_table_cell: false,
            image_capture: None,
            spoiler_open: false,
        }
    }

    fn push_inline_html(&mut self, html: &str, plain: Option<&str>) {
        if let Some(cap) = &mut self.image_capture {
            if let Some(p) = plain {
                cap.alt.push_str(p);
            }
            return;
        }
        if self.in_table_cell {
            if let Some(tbl) = &mut self.active_table {
                tbl.cur_cell_html.push_str(html);
                if let Some(p) = plain {
                    tbl.cur_cell_plain.push_str(p);
                }
            }
        } else if self.heading_level.is_some() {
            self.heading_buf.push_str(html);
        } else if let Some(frame) = self.list_stack.last_mut()
            && let Some(item) = frame.cur_item.as_mut()
        {
            item.push_str(html);
        } else if self.blockquote_depth > 0 {
            self.blockquote_buf.push_str(html);
        } else if self.in_paragraph {
            self.para_buf.push_str(html);
        } else if self.details_depth > 0 {
            self.details_buf.push_str(html);
        } else {
            self.para_buf.push_str(html);
            self.in_paragraph = true;
        }
    }

    fn push_text(&mut self, text: &str) {
        if let Some(cap) = &mut self.image_capture {
            cap.alt.push_str(text);
            return;
        }
        if self.in_code_block {
            self.code_buf.push_str(text);
            return;
        }
        let mut rest = text;
        while let Some(pos) = rest.find("||") {
            let seg = &rest[..pos];
            self.push_inline_html(&escape_html(seg), Some(seg));
            if self.spoiler_open {
                self.push_inline_html("</tg-spoiler>", None);
                self.spoiler_open = false;
            } else {
                self.push_inline_html("<tg-spoiler>", None);
                self.spoiler_open = true;
            }
            rest = &rest[pos + 2..];
        }
        if !rest.is_empty() {
            self.push_inline_html(&escape_html(rest), Some(rest));
        }
    }

    fn close_dangling_spoiler(&mut self, s: &mut String) {
        if self.spoiler_open {
            s.push_str("</tg-spoiler>");
            self.spoiler_open = false;
        }
    }

    fn emit_block(&mut self, block_html: &str) {
        if block_html.trim().is_empty() {
            return;
        }
        if self.details_depth > 0 {
            self.details_buf.push_str(block_html);
        } else {
            self.blocks.push(block_html.to_owned());
        }
    }

    fn handle_raw_html(&mut self, html: &str) {
        let mut i = 0usize;
        while i < html.len() {
            let Some(rel_lt) = html[i..].find('<') else {
                self.push_raw_text_segment(&html[i..]);
                break;
            };
            if rel_lt > 0 {
                self.push_raw_text_segment(&html[i..i + rel_lt]);
            }
            let tag_start = i + rel_lt;
            let Some(rel_gt) = html[tag_start..].find('>') else {
                self.push_raw_text_segment(&html[tag_start..]);
                break;
            };
            let tag_end = tag_start + rel_gt + 1;
            let raw_tag = &html[tag_start..tag_end];
            let (name, is_open_attr) = parse_html_tag_name_and_open(raw_tag);
            match name.as_deref() {
                Some("details") => {
                    if self.blockquote_depth > 0 {
                        self.push_inline_html("<tg-spoiler>", None);
                        self.spoiler_open = true;
                    } else if self.details_depth == 0 {
                        self.details_buf.clear();
                        if is_open_attr {
                            self.details_buf.push_str("<details open>");
                        } else {
                            self.details_buf.push_str("<details>");
                        }
                        self.details_depth = 1;
                    }
                }
                Some("/details") => {
                    if self.blockquote_depth > 0 && self.spoiler_open {
                        self.push_inline_html("</tg-spoiler>", None);
                        self.spoiler_open = false;
                    } else if self.details_depth > 0 {
                        if self.summary_open {
                            self.details_buf.push_str("</summary>");
                            self.summary_open = false;
                        }
                        self.details_buf.push_str("</details>");
                        self.details_depth = 0;
                        let finished = std::mem::take(&mut self.details_buf);
                        self.blocks.push(finished);
                    }
                }
                Some("summary") => {
                    if self.blockquote_depth > 0 {
                        self.push_inline_html("<b>", None);
                    } else if self.details_depth > 0 && !self.summary_open {
                        self.details_buf.push_str("<summary>");
                        self.summary_open = true;
                    }
                }
                Some("/summary") => {
                    if self.blockquote_depth > 0 {
                        self.push_inline_html("</b><br/>", None);
                    } else if self.details_depth > 0 && self.summary_open {
                        self.details_buf.push_str("</summary>");
                        self.summary_open = false;
                    }
                }
                Some("br") | Some("br/") => {
                    self.push_inline_html("<br/>", Some(" "));
                }
                _ => {
                    self.push_raw_text_segment(raw_tag);
                }
            }
            i = tag_end;
        }
    }

    fn push_raw_text_segment(&mut self, seg: &str) {
        if self.details_depth > 0 && !self.in_paragraph && self.list_stack.is_empty() {
            let trimmed = seg.trim_matches(['\r', '\n']);
            if trimmed.is_empty() {
                return;
            }
            if self.summary_open {
                self.details_buf.push_str(&escape_html(trimmed));
            } else {
                let escaped = escape_html(trimmed).replace('\n', "<br/>");
                self.details_buf.push_str(&format!("<p>{escaped}</p>"));
            }
        } else {
            let escaped = escape_html(seg);
            if self.in_paragraph || self.blockquote_depth > 0 || self.heading_level.is_some() {
                self.push_inline_html(&escaped, Some(seg));
            } else if !seg.trim().is_empty() {
                self.emit_block(&format!("<p>{}</p>", escaped.trim().replace('\n', "<br/>")));
            }
        }
    }

    fn handle_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    if !self.in_table_cell
                        && self.list_stack.is_empty()
                        && self.blockquote_depth == 0
                    {
                        self.in_paragraph = true;
                        self.para_buf.clear();
                    } else if self.blockquote_depth > 0 && self.blockquote_need_sep {
                        self.blockquote_buf.push_str("<br/><br/>");
                        self.blockquote_need_sep = false;
                    }
                }
                Tag::Heading { level, .. } => {
                    let hnum = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    };
                    self.heading_level = Some(hnum);
                    self.heading_buf.clear();
                }
                Tag::BlockQuote(kind) => {
                    if self.blockquote_depth == 0 {
                        self.blockquote_buf.clear();
                        self.blockquote_need_sep = false;
                    } else if !self.blockquote_buf.is_empty()
                        && !self.blockquote_buf.ends_with("<br/>")
                    {
                        self.blockquote_buf.push_str("<br/>");
                    }
                    self.blockquote_depth += 1;
                    if let Some(k) = kind {
                        let label = match k {
                            BlockQuoteKind::Note => "ℹ️ <b>Note</b><br/>",
                            BlockQuoteKind::Tip => "💡 <b>Tip</b><br/>",
                            BlockQuoteKind::Important => "❗ <b>Important</b><br/>",
                            BlockQuoteKind::Warning => "⚠️ <b>Warning</b><br/>",
                            BlockQuoteKind::Caution => "🚨 <b>Caution</b><br/>",
                        };
                        self.blockquote_buf.push_str(label);
                    }
                }
                Tag::CodeBlock(kind) => {
                    self.in_code_block = true;
                    self.code_buf.clear();
                    self.code_lang = match kind {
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
                    let (ordered, tag_open) = match start {
                        Some(n) if n > 1 => (true, format!("<ol start=\"{n}\">")),
                        Some(_) => (true, "<ol>".to_owned()),
                        None => (false, "<ul>".to_owned()),
                    };
                    self.list_stack.push(ListFrame {
                        ordered,
                        tag_open,
                        items: Vec::new(),
                        cur_item: None,
                    });
                }
                Tag::Item => {
                    if let Some(frame) = self.list_stack.last_mut() {
                        frame.cur_item = Some(String::new());
                    }
                }
                Tag::Emphasis => self.push_inline_html("<i>", None),
                Tag::Strong => self.push_inline_html("<b>", None),
                Tag::Strikethrough => self.push_inline_html("<s>", None),
                Tag::Link { dest_url, .. } => {
                    let safe = is_safe_url(&dest_url);
                    self.link_stack.push(safe);
                    if safe {
                        let open = format!("<a href=\"{}\">", escape_html(&dest_url));
                        self.push_inline_html(&open, None);
                    }
                }
                Tag::Image { dest_url, .. } => {
                    let in_link = self.link_stack.last().copied().unwrap_or(false);
                    let safe = !in_link && is_safe_url(&dest_url);
                    self.image_capture = Some(RichImageCapture {
                        url: dest_url.into_string(),
                        safe,
                        alt: String::new(),
                    });
                }
                Tag::Table(alignments) => {
                    self.active_table = Some(RichTableBuilder::new(alignments));
                }
                Tag::TableHead => {
                    if let Some(tbl) = &mut self.active_table {
                        tbl.in_head = true;
                        tbl.cur_row_plain.clear();
                        tbl.cur_row_html.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(tbl) = &mut self.active_table {
                        tbl.in_head = false;
                        tbl.cur_row_plain.clear();
                        tbl.cur_row_html.clear();
                    }
                }
                Tag::TableCell => {
                    self.in_table_cell = true;
                    if let Some(tbl) = &mut self.active_table {
                        tbl.cur_cell_plain.clear();
                        tbl.cur_cell_html.clear();
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Paragraph => {
                    if self.in_paragraph {
                        self.in_paragraph = false;
                        let mut html = std::mem::take(&mut self.para_buf).trim().to_owned();
                        self.close_dangling_spoiler(&mut html);
                        if !html.is_empty() {
                            self.emit_block(&format!("<p>{html}</p>"));
                        }
                    } else if self.blockquote_depth > 0 {
                        self.blockquote_need_sep = true;
                    } else if let Some(frame) = self.list_stack.last_mut()
                        && let Some(item) = frame.cur_item.as_mut()
                        && !item.is_empty()
                        && !item.ends_with("<br/>")
                    {
                        item.push_str("<br/>");
                    }
                }
                TagEnd::Heading(_) => {
                    if let Some(lvl) = self.heading_level.take() {
                        let mut html = std::mem::take(&mut self.heading_buf).trim().to_owned();
                        self.close_dangling_spoiler(&mut html);
                        if !html.is_empty() {
                            self.emit_block(&format!("<h{lvl}>{html}</h{lvl}>"));
                        }
                    }
                }
                TagEnd::BlockQuote(_) => {
                    self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
                    if self.blockquote_depth == 0 {
                        let raw = std::mem::take(&mut self.blockquote_buf);
                        let mut trimmed = trim_trailing_br(&raw).trim().to_owned();
                        self.close_dangling_spoiler(&mut trimmed);
                        if !trimmed.is_empty() {
                            self.emit_block(&format!("<blockquote>{trimmed}</blockquote>"));
                        }
                        self.blockquote_need_sep = false;
                    }
                }
                TagEnd::CodeBlock => {
                    self.in_code_block = false;
                    let body = self.code_buf.trim_end_matches('\n').to_owned();
                    let block = if self.code_lang.is_empty() {
                        format!("<pre>{}</pre>", escape_html(&body))
                    } else {
                        format!(
                            "<pre><code class=\"language-{}\">{}</code></pre>",
                            escape_html(&self.code_lang),
                            escape_html(&body)
                        )
                    };
                    if let Some(frame) = self.list_stack.last_mut()
                        && let Some(item) = frame.cur_item.as_mut()
                    {
                        if !item.is_empty() {
                            item.push_str("<br/>");
                        }
                        item.push_str(&format!("<code>{}</code>", escape_html(&body)));
                    } else if self.blockquote_depth > 0 {
                        if !self.blockquote_buf.is_empty() {
                            self.blockquote_buf.push_str("<br/>");
                        }
                        self.blockquote_buf
                            .push_str(&format!("<code>{}</code>", escape_html(&body)));
                    } else {
                        self.emit_block(&block);
                    }
                    self.code_buf.clear();
                    self.code_lang.clear();
                }
                TagEnd::List(_) => {
                    if let Some(frame) = self.list_stack.pop() {
                        let ol_start = if frame.ordered {
                            parse_ol_start(&frame.tag_open).unwrap_or(1)
                        } else {
                            1
                        };
                        let close = if frame.ordered { "</ol>" } else { "</ul>" };
                        let mut list_html = frame.tag_open;
                        for it in frame.items {
                            list_html.push_str("<li>");
                            list_html.push_str(it.trim());
                            list_html.push_str("</li>");
                        }
                        list_html.push_str(close);
                        if let Some(parent) = self.list_stack.last_mut()
                            && let Some(p_item) = parent.cur_item.as_mut()
                        {
                            p_item.push_str(&list_html);
                        } else if self.blockquote_depth > 0 {
                            let mut flat = Vec::new();
                            let raw_items = extract_balanced_elements(&list_html, "<li>", "</li>");
                            for (idx, it) in raw_items.iter().enumerate() {
                                let inner = it
                                    .strip_prefix("<li>")
                                    .and_then(|s| s.strip_suffix("</li>"))
                                    .unwrap_or(it.as_str())
                                    .trim();
                                if frame.ordered {
                                    flat.push(format!("{}. {inner}", ol_start + idx as u64));
                                } else {
                                    flat.push(format!("• {inner}"));
                                }
                            }
                            if !flat.is_empty() {
                                if !self.blockquote_buf.is_empty()
                                    && !self.blockquote_buf.ends_with("<br/>")
                                {
                                    self.blockquote_buf.push_str("<br/>");
                                }
                                self.blockquote_buf.push_str(&flat.join("<br/>"));
                            }
                        } else {
                            self.emit_block(&list_html);
                        }
                    }
                }
                TagEnd::Item => {
                    if let Some(frame) = self.list_stack.last_mut()
                        && let Some(item) = frame.cur_item.take()
                    {
                        frame.items.push(trim_trailing_br(&item).to_owned());
                    }
                }
                TagEnd::Emphasis => self.push_inline_html("</i>", None),
                TagEnd::Strong => self.push_inline_html("</b>", None),
                TagEnd::Strikethrough => self.push_inline_html("</s>", None),
                TagEnd::Link => {
                    if self.link_stack.pop().unwrap_or(false) {
                        self.push_inline_html("</a>", None);
                    }
                }
                TagEnd::Image => {
                    if let Some(cap) = self.image_capture.take() {
                        let alt_clean = cap.alt.trim().to_owned();
                        let rendered_img = if cap.safe {
                            let label = if alt_clean.is_empty() {
                                "🖼 image"
                            } else {
                                &alt_clean
                            };
                            format!(
                                "<a href=\"{}\">{}</a>",
                                escape_html(&cap.url),
                                escape_html(label)
                            )
                        } else if !alt_clean.is_empty() {
                            format!("🖼 <code>{}</code>", escape_html(&alt_clean))
                        } else {
                            "🖼 <code>image</code>".to_owned()
                        };
                        self.push_inline_html(&rendered_img, Some(&alt_clean));
                    }
                }
                TagEnd::TableCell => {
                    self.in_table_cell = false;
                    let close_sp = self.spoiler_open;
                    self.spoiler_open = false;
                    if let Some(tbl) = &mut self.active_table {
                        let plain = std::mem::take(&mut tbl.cur_cell_plain);
                        let mut html = std::mem::take(&mut tbl.cur_cell_html).trim().to_owned();
                        if close_sp {
                            html.push_str("</tg-spoiler>");
                        }
                        tbl.cur_row_plain.push(plain);
                        tbl.cur_row_html.push(html);
                    }
                }
                TagEnd::TableHead => {
                    if let Some(tbl) = &mut self.active_table {
                        tbl.headers_plain = std::mem::take(&mut tbl.cur_row_plain);
                        tbl.headers_html = std::mem::take(&mut tbl.cur_row_html);
                        tbl.in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(tbl) = &mut self.active_table {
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
                    if let Some(tbl) = self.active_table.take() {
                        let captured = CapturedTable::new(
                            tbl.headers_plain,
                            tbl.headers_html,
                            tbl.alignments,
                            tbl.rows_plain,
                            tbl.rows_html,
                        );
                        let block =
                            render_rich_table_block(&captured, self.table_mode, self.max_box_width);
                        if block.starts_with("<blockquote") {
                            for b in normalize_html_to_rich_blocks(&block) {
                                self.emit_block(&b);
                            }
                        } else {
                            self.emit_block(&block);
                        }
                        self.tables.push(captured);
                    }
                }
                _ => {}
            },
            Event::Text(text) => self.push_text(&text),
            Event::Code(code) => {
                let html = format!("<code>{}</code>", escape_html(&code));
                self.push_inline_html(&html, Some(&code));
            }
            Event::SoftBreak => {
                if self.in_code_block {
                    self.code_buf.push('\n');
                } else if self.in_table_cell {
                    self.push_inline_html(" ", Some(" "));
                } else {
                    self.push_inline_html("<br/>", Some("\n"));
                }
            }
            Event::HardBreak => {
                let html = if self.in_table_cell { " " } else { "<br/>" };
                self.push_inline_html(html, Some(" "));
            }
            Event::Rule => self.emit_block("<hr/>"),
            Event::TaskListMarker(checked) => {
                let cb = if checked {
                    "<input type=\"checkbox\" checked/> "
                } else {
                    "<input type=\"checkbox\"/> "
                };
                if let Some(frame) = self.list_stack.last_mut()
                    && let Some(item) = frame.cur_item.as_mut()
                {
                    item.push_str(cb);
                }
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                if self.in_code_block {
                    self.code_buf.push_str(&html);
                } else if self.in_table_cell {
                    if let Some(tbl) = &mut self.active_table {
                        tbl.cur_cell_plain.push_str(&html);
                        tbl.cur_cell_html.push_str(&escape_html(&html));
                    }
                } else {
                    self.handle_raw_html(&html);
                }
            }
            Event::FootnoteReference(name) => {
                let html = format!("<code>[{}]</code>", escape_html(&name));
                self.push_inline_html(&html, Some(&name));
            }
            Event::InlineMath(m) => {
                let html = format!("<tg-math>{}</tg-math>", escape_html(&m));
                self.push_inline_html(&html, Some(&m));
            }
            Event::DisplayMath(m) => {
                let block = format!("<tg-math-block>{}</tg-math-block>", escape_html(&m));
                self.emit_block(&block);
            }
        }
    }

    fn finish(mut self) -> (Vec<String>, Vec<CapturedTable>) {
        if self.in_paragraph && !self.para_buf.trim().is_empty() {
            let mut html = std::mem::take(&mut self.para_buf).trim().to_owned();
            self.close_dangling_spoiler(&mut html);
            self.emit_block(&format!("<p>{html}</p>"));
        }
        if self.details_depth > 0 {
            if self.summary_open {
                self.details_buf.push_str("</summary>");
                self.summary_open = false;
            }
            self.details_buf.push_str("</details>");
            let buf = std::mem::take(&mut self.details_buf);
            self.blocks.push(buf);
        }
        (self.blocks, self.tables)
    }
}

pub const RICH_MAX_CHARS: usize = 28_000;
pub const RICH_MAX_BLOCKS: usize = 400;

pub fn compile_markdown_to_rich_blocks(
    md: &str,
    opts: &RenderOptions,
) -> (Vec<String>, Vec<CapturedTable>) {
    let mut cm_opts = Options::empty();
    cm_opts.insert(Options::ENABLE_TABLES);
    cm_opts.insert(Options::ENABLE_STRIKETHROUGH);
    cm_opts.insert(Options::ENABLE_TASKLISTS);
    cm_opts.insert(Options::ENABLE_FOOTNOTES);
    cm_opts.insert(Options::ENABLE_MATH);
    cm_opts.insert(Options::ENABLE_GFM);

    let mut compiler = RichCompiler::new(opts.table_mode, opts.max_box_width);
    for event in Parser::new_ext(md, cm_opts) {
        compiler.handle_event(event);
    }
    compiler.finish()
}

pub fn render_rich_markdown_to_chunks(md: &str, opts: &RenderOptions) -> RenderedOutput {
    let (blocks, tables) = compile_markdown_to_rich_blocks(md, opts);
    let html_chunks = chunk_rich_blocks(&blocks, RICH_MAX_CHARS, RICH_MAX_BLOCKS);
    RenderedOutput {
        html_chunks,
        tables,
    }
}

pub fn render_rich_table_block(
    table: &CapturedTable,
    table_mode: TableMode,
    max_box_width: usize,
) -> String {
    let ncols = table
        .headers
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return String::new();
    }

    match table_mode {
        TableMode::Rich | TableMode::Auto => {
            if ncols > 20 {
                return render_wide_table_as_list(table);
            }
            let open_tag = if ncols >= 5 {
                "<table bordered striped compact>"
            } else {
                "<table bordered striped>"
            };
            let mut out = String::from(open_tag);
            if !table.html_headers.is_empty() || !table.headers.is_empty() {
                out.push_str("<tr>");
                for c in 0..ncols {
                    let raw_cell = table
                        .html_headers
                        .get(c)
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_else(|| {
                            table
                                .headers
                                .get(c)
                                .map(|s| escape_html(s))
                                .unwrap_or_default()
                        });
                    let cell = sanitize_rich_table_cell(&raw_cell);
                    let align = align_attr(table.alignments.get(c).copied());
                    out.push_str(&format!("<th{align}>{cell}</th>"));
                }
                out.push_str("</tr>");
            }
            let row_count = table.html_rows.len().max(table.rows.len());
            for r in 0..row_count {
                out.push_str("<tr>");
                for c in 0..ncols {
                    let raw_cell = table
                        .html_rows
                        .get(r)
                        .and_then(|row| row.get(c))
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_else(|| {
                            table
                                .rows
                                .get(r)
                                .and_then(|row| row.get(c))
                                .map(|s| escape_html(s))
                                .unwrap_or_default()
                        });
                    let cell = sanitize_rich_table_cell(&raw_cell);
                    let align = align_attr(table.alignments.get(c).copied());
                    out.push_str(&format!("<td{align}>{cell}</td>"));
                }
                out.push_str("</tr>");
            }
            out.push_str("</table>");
            out
        }
        TableMode::Box => render_box_table(table, max_box_width, true)
            .unwrap_or_else(|| render_cards_as_rich_blocks(table)),
        TableMode::Cards => render_cards_as_rich_blocks(table),
        TableMode::Image => {
            let cols = table.headers.len();
            let rows = table.rows.len();
            format!("<p><code>[Table: {cols} columns × {rows} rows — rendered as PNG]</code></p>")
        }
    }
}

fn align_attr(align: Option<TableAlignment>) -> &'static str {
    match align {
        Some(TableAlignment::Center) => " align=\"center\"",
        Some(TableAlignment::Right) => " align=\"right\"",
        _ => "",
    }
}

fn sanitize_rich_table_cell(raw: &str) -> String {
    let mut s = raw
        .replace("<br/>", " ")
        .replace("<br>", " ")
        .replace(['\r', '\n'], " ");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    s.trim().to_owned()
}

fn render_wide_table_as_list(table: &CapturedTable) -> String {
    let mut out = String::from("<ul>");
    for (r_idx, row) in table.rows.iter().enumerate() {
        let mut parts = Vec::new();
        for (c_idx, val) in row.iter().enumerate() {
            let v = val.trim();
            if v.is_empty() {
                continue;
            }
            let key = table
                .headers
                .get(c_idx)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("Col");
            parts.push(format!("<b>{}:</b> {}", escape_html(key), escape_html(v)));
        }
        if !parts.is_empty() {
            out.push_str(&format!(
                "<li><b>Row {}:</b> {}</li>",
                r_idx + 1,
                parts.join(" · ")
            ));
        }
    }
    if out == "<ul>" {
        out.push_str("<li>(empty table)</li>");
    }
    out.push_str("</ul>");
    out
}

fn render_cards_as_rich_blocks(table: &CapturedTable) -> String {
    let card_html = render_card_table(table);
    let clean = card_html.trim();
    if clean.is_empty() {
        String::new()
    } else {
        normalize_html_to_rich_html(clean)
    }
}

pub fn chunk_rich_blocks(blocks: &[String], max_chars: usize, max_blocks: usize) -> Vec<String> {
    let max_chars = max_chars.max(256);
    let max_blocks = max_blocks.max(8);

    let mut normalized = Vec::new();
    for b in blocks {
        let trimmed = b.trim();
        if trimmed.is_empty() {
            continue;
        }
        split_oversized_block(trimmed, max_chars, max_blocks, &mut normalized);
    }
    if normalized.is_empty() {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cur_chars = 0usize;
    let mut cur_weight = 0usize;

    for block in normalized {
        let b_chars = block.chars().count();
        let b_weight = count_block_weight(&block);
        let sep_chars = if cur.is_empty() { 0 } else { 1 };
        if !cur.is_empty()
            && (cur_chars + sep_chars + b_chars > max_chars || cur_weight + b_weight > max_blocks)
        {
            chunks.push(std::mem::take(&mut cur));
            cur_chars = 0;
            cur_weight = 0;
        }
        if !cur.is_empty() {
            cur.push('\n');
            cur_chars += 1;
        }
        cur.push_str(&block);
        cur_chars += b_chars;
        cur_weight += b_weight;
    }

    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn count_block_weight(block: &str) -> usize {
    1 + block.matches("<li>").count() + block.matches("<tr>").count()
}

fn split_oversized_block(block: &str, max_chars: usize, max_blocks: usize, out: &mut Vec<String>) {
    if block.chars().count() <= max_chars && count_block_weight(block) <= max_blocks {
        out.push(block.to_owned());
        return;
    }

    if block.starts_with("<table") && block.ends_with("</table>") {
        if split_rich_table(block, max_chars, max_blocks, out) {
            return;
        }
    } else if (block.starts_with("<ul>") && block.ends_with("</ul>"))
        || (block.starts_with("<ol") && block.ends_with("</ol>"))
    {
        if split_rich_list(block, max_chars, max_blocks, out) {
            return;
        }
    } else if block.starts_with("<pre") && block.ends_with("</pre>") {
        if split_rich_pre(block, max_chars, out) {
            return;
        }
    } else if let Some((open, inner, close)) = unwrap_simple_block(block) {
        let parts = split_tagged_html_inner(inner, open, close, max_chars);
        for p in parts {
            out.push(p);
        }
        return;
    }

    let safe_limit = max_chars.saturating_sub(8).max(16);
    for slice in split_html_text_preserve_tags(block, safe_limit) {
        out.push(slice);
    }
}

fn split_rich_table(
    block: &str,
    max_chars: usize,
    max_blocks: usize,
    out: &mut Vec<String>,
) -> bool {
    let Some(gt) = block.find('>') else {
        return false;
    };
    let open_tag = &block[..=gt];
    let Some(body) = block[gt + 1..].strip_suffix("</table>") else {
        return false;
    };
    let rows = extract_balanced_elements(body, "<tr>", "</tr>");
    if rows.is_empty() {
        return false;
    }

    let (header_row, data_rows): (Option<&str>, &[String]) = if rows[0].contains("<th") {
        (Some(rows[0].as_str()), &rows[1..])
    } else {
        (None, &rows[..])
    };

    if data_rows.is_empty() {
        out.push(block.to_owned());
        return true;
    }

    let header_chars = header_row.map(|h| h.chars().count()).unwrap_or(0);
    let header_weight = usize::from(header_row.is_some());
    let wrapper_chars = open_tag.chars().count() + "</table>".len() + header_chars;
    let max_row_budget = max_blocks.saturating_sub(1 + header_weight).max(1);

    let mut cur_rows = String::new();
    let mut cur_chars = wrapper_chars;
    let mut cur_row_cnt = 0usize;

    for row in data_rows {
        let rc = row.chars().count();
        if cur_row_cnt > 0 && (cur_chars + rc > max_chars || cur_row_cnt >= max_row_budget) {
            let mut piece = String::from(open_tag);
            if let Some(h) = header_row {
                piece.push_str(h);
            }
            piece.push_str(&cur_rows);
            piece.push_str("</table>");
            out.push(piece);
            cur_rows.clear();
            cur_chars = wrapper_chars;
            cur_row_cnt = 0;
        }
        cur_rows.push_str(row);
        cur_chars += rc;
        cur_row_cnt += 1;
    }

    if !cur_rows.is_empty() {
        let mut piece = String::from(open_tag);
        if let Some(h) = header_row {
            piece.push_str(h);
        }
        piece.push_str(&cur_rows);
        piece.push_str("</table>");
        out.push(piece);
    }
    true
}

fn split_rich_list(
    block: &str,
    max_chars: usize,
    max_blocks: usize,
    out: &mut Vec<String>,
) -> bool {
    let is_ordered = block.starts_with("<ol");
    let close_tag = if is_ordered { "</ol>" } else { "</ul>" };
    let Some(gt) = block.find('>') else {
        return false;
    };
    let Some(body) = block[gt + 1..].strip_suffix(close_tag) else {
        return false;
    };
    let items = extract_balanced_elements(body, "<li>", "</li>");
    if items.len() <= 1 {
        return false;
    }

    let base_start = if is_ordered {
        parse_ol_start(&block[..=gt]).unwrap_or(1)
    } else {
        1
    };
    let max_item_weight = max_blocks.saturating_sub(2).max(1);

    let mut chunk_start_idx = 0usize;
    let mut cur_items = String::new();
    let mut cur_chars = 32usize;
    let mut cur_weight = 0usize;

    for (idx, item) in items.iter().enumerate() {
        let ic = item.chars().count();
        let iw = count_block_weight(item);
        if cur_weight > 0 && (cur_chars + ic > max_chars || cur_weight + iw > max_item_weight) {
            let open_tag = if is_ordered {
                let n = base_start + chunk_start_idx as u64;
                if n == 1 {
                    "<ol>".to_owned()
                } else {
                    format!("<ol start=\"{n}\">")
                }
            } else {
                "<ul>".to_owned()
            };
            out.push(format!("{open_tag}{cur_items}{close_tag}"));
            cur_items.clear();
            cur_chars = 32;
            cur_weight = 0;
            chunk_start_idx = idx;
        }
        cur_items.push_str(item);
        cur_chars += ic;
        cur_weight += iw;
    }

    if !cur_items.is_empty() {
        let open_tag = if is_ordered {
            let n = base_start + chunk_start_idx as u64;
            if n == 1 {
                "<ol>".to_owned()
            } else {
                format!("<ol start=\"{n}\">")
            }
        } else {
            "<ul>".to_owned()
        };
        out.push(format!("{open_tag}{cur_items}{close_tag}"));
    }
    true
}

fn parse_ol_start(open_tag: &str) -> Option<u64> {
    let idx = open_tag.find("start=\"")?;
    let rest = &open_tag[idx + 7..];
    let end = rest.find('"')?;
    rest[..end].parse::<u64>().ok()
}

fn split_rich_pre(block: &str, max_chars: usize, out: &mut Vec<String>) -> bool {
    let Some(body) = block.strip_suffix("</pre>") else {
        return false;
    };
    let (open_wrap, inner, close_wrap) = if let Some(rest) = body.strip_prefix("<pre><code") {
        let Some(gt) = rest.find('>') else {
            return false;
        };
        let open = format!("<pre><code{}>", &rest[..gt]);
        let code_body = rest[gt + 1..]
            .strip_suffix("</code>")
            .unwrap_or(&rest[gt + 1..]);
        (open, code_body, "</code></pre>")
    } else if let Some(rest) = body.strip_prefix("<pre>") {
        ("<pre>".to_owned(), rest, "</pre>")
    } else {
        return false;
    };

    let budget = max_chars
        .saturating_sub(open_wrap.chars().count() + close_wrap.len() + 4)
        .max(64);
    let mut cur = String::new();
    let mut cur_chars = 0usize;

    for line in inner.split_inclusive('\n') {
        let lc = line.chars().count();
        if lc > budget {
            if !cur.is_empty() {
                out.push(format!("{open_wrap}{cur}{close_wrap}"));
                cur.clear();
                cur_chars = 0;
            }
            for seg in split_escaped_chars_safe(line, budget) {
                out.push(format!("{open_wrap}{seg}{close_wrap}"));
            }
            continue;
        }
        if cur_chars > 0 && cur_chars + lc > budget {
            out.push(format!("{open_wrap}{cur}{close_wrap}"));
            cur.clear();
            cur_chars = 0;
        }
        cur.push_str(line);
        cur_chars += lc;
    }
    if !cur.is_empty() {
        out.push(format!("{open_wrap}{cur}{close_wrap}"));
    }
    true
}

fn unwrap_simple_block(block: &str) -> Option<(&str, &str, &str)> {
    for (prefix, close) in [
        ("<p>", "</p>"),
        ("<blockquote expandable>", "</blockquote>"),
        ("<blockquote>", "</blockquote>"),
    ] {
        if let Some(rest) = block.strip_prefix(prefix)
            && let Some(inner) = rest.strip_suffix(close)
        {
            return Some((prefix, inner, close));
        }
    }
    None
}

fn split_tagged_html_inner(
    inner: &str,
    open_wrap: &str,
    close_wrap: &str,
    max_chars: usize,
) -> Vec<String> {
    let budget = max_chars
        .saturating_sub(open_wrap.chars().count() + close_wrap.len() + 64)
        .max(64);
    split_html_text_preserve_tags(inner, budget)
        .into_iter()
        .map(|part| format!("{open_wrap}{part}{close_wrap}"))
        .collect()
}

fn split_html_text_preserve_tags(html: &str, budget: usize) -> Vec<String> {
    if html.chars().count() <= budget {
        return vec![html.to_owned()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_chars = 0usize;
    let mut open_tags: Vec<(String, String)> = Vec::new();
    let mut i = 0usize;

    let reopen_stack = |buf: &mut String, stack: &[(String, String)]| {
        for (open_full, _) in stack {
            buf.push_str(open_full);
        }
    };
    let close_stack = |buf: &mut String, stack: &[(String, String)]| {
        for (_, name) in stack.iter().rev() {
            buf.push_str("</");
            buf.push_str(name);
            buf.push('>');
        }
    };

    while i < html.len() {
        if html.as_bytes()[i] == b'<'
            && let Some(rel_gt) = html[i..].find('>')
        {
            let tag = &html[i..=i + rel_gt];
            let tc = tag.chars().count();
            if cur_chars + tc + 40 > budget && !cur.is_empty() {
                close_stack(&mut cur, &open_tags);
                out.push(std::mem::take(&mut cur));
                reopen_stack(&mut cur, &open_tags);
                cur_chars = cur.chars().count();
            }
            cur.push_str(tag);
            cur_chars += tc;
            let trimmed = tag.trim_start_matches('<').trim_end_matches('>').trim();
            if let Some(closing) = trimmed.strip_prefix('/') {
                let cname = closing.split_whitespace().next().unwrap_or("");
                if let Some(pos) = open_tags.iter().rposition(|(_, n)| n == cname) {
                    open_tags.remove(pos);
                }
            } else if !trimmed.ends_with('/') {
                let oname = trimmed.split_whitespace().next().unwrap_or("").to_owned();
                if matches!(
                    oname.as_str(),
                    "b" | "i" | "u" | "s" | "code" | "a" | "tg-spoiler" | "tg-math"
                ) {
                    open_tags.push((tag.to_owned(), oname));
                }
            }
            i += rel_gt + 1;
            continue;
        }

        let token_end = if html.as_bytes()[i] == b'&'
            && let Some(semi) = html[i..].find(';')
            && semi <= 12
        {
            i + semi + 1
        } else {
            let ch = html[i..].chars().next().unwrap();
            i + ch.len_utf8()
        };
        let tok = &html[i..token_end];
        let tc = tok.chars().count();
        if cur_chars + tc + 40 > budget && !cur.is_empty() {
            close_stack(&mut cur, &open_tags);
            out.push(std::mem::take(&mut cur));
            reopen_stack(&mut cur, &open_tags);
            cur_chars = cur.chars().count();
        }
        cur.push_str(tok);
        cur_chars += tc;
        i = token_end;
    }

    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn split_escaped_chars_safe(text: &str, budget: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_chars = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        let next = if text.as_bytes()[i] == b'&'
            && let Some(semi) = text[i..].find(';')
            && semi <= 12
        {
            i + semi + 1
        } else {
            i + text[i..].chars().next().unwrap().len_utf8()
        };
        let seg = &text[i..next];
        let sc = seg.chars().count();
        if cur_chars > 0 && cur_chars + sc > budget {
            out.push(std::mem::take(&mut cur));
            cur_chars = 0;
        }
        cur.push_str(seg);
        cur_chars += sc;
        i = next;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn extract_balanced_elements(body: &str, open_prefix: &str, close_tag: &str) -> Vec<String> {
    let tag_name = open_prefix.trim_start_matches('<').trim_end_matches('>');
    let open_prefix_no_gt = &open_prefix[..open_prefix.len() - 1];
    let mut items = Vec::new();
    let mut i = 0usize;
    while i < body.len() {
        let Some(rel_start) = body[i..].find(open_prefix_no_gt) else {
            break;
        };
        let start = i + rel_start;
        let after = &body[start + open_prefix_no_gt.len()..];
        let valid_start = after.starts_with('>') || after.starts_with(char::is_whitespace);
        if !valid_start {
            i = start + 1;
            continue;
        }
        let mut depth = 0usize;
        let mut cursor = start;
        let mut matched_end = None;
        while cursor < body.len() {
            if let Some(rel_lt) = body[cursor..].find('<') {
                let pos = cursor + rel_lt;
                if body[pos..].starts_with(close_tag) {
                    depth = depth.saturating_sub(1);
                    cursor = pos + close_tag.len();
                    if depth == 0 {
                        matched_end = Some(cursor);
                        break;
                    }
                    continue;
                }
                let open_cand = &body[pos + 1..];
                if let Some(tail) = open_cand.strip_prefix(tag_name)
                    && (tail.starts_with('>') || tail.starts_with(char::is_whitespace))
                {
                    depth += 1;
                }
                cursor = pos + 1;
            } else {
                break;
            }
        }
        if let Some(end) = matched_end {
            items.push(body[start..end].to_owned());
            i = end;
        } else {
            break;
        }
    }
    items
}

pub fn normalize_html_to_rich_blocks(html: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut i = 0usize;
    let mut loose_start = 0usize;

    while i < html.len() {
        if html.as_bytes()[i] == b'<'
            && let Some(rel_gt) = html[i..].find('>')
        {
            let tag_end = i + rel_gt + 1;
            let raw_tag = &html[i..tag_end];
            if let Some(bname) = match_block_open_tag(raw_tag) {
                let loose = &html[loose_start..i];
                push_loose_paragraphs(loose, &mut blocks);
                if bname == "hr" {
                    blocks.push("<hr/>".to_owned());
                    i = tag_end;
                    loose_start = i;
                    continue;
                }
                let end_pos = find_matching_block_close(html, tag_end, bname);
                let block_slice = &html[i..end_pos];
                let cleaned = if bname == "pre" {
                    block_slice.to_owned()
                } else if bname == "blockquote" {
                    block_slice
                        .replace("\r\n", "\n")
                        .replace("<br>", "<br/>")
                        .replace('\n', "<br/>")
                } else {
                    block_slice.replace("<br>", "<br/>")
                };
                blocks.push(cleaned);
                i = end_pos;
                loose_start = i;
                continue;
            }
            i = tag_end;
            continue;
        }
        let ch_len = html[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += ch_len;
    }

    push_loose_paragraphs(&html[loose_start..], &mut blocks);
    blocks
}

pub fn normalize_html_to_rich_html(html: &str) -> String {
    normalize_html_to_rich_blocks(html).join("\n")
}

fn match_block_open_tag(raw_tag: &str) -> Option<&'static str> {
    let inner = raw_tag.trim_start_matches('<').trim_end_matches('>').trim();
    if inner.starts_with('/') {
        return None;
    }
    let name = inner
        .trim_end_matches('/')
        .split_whitespace()
        .next()?
        .to_ascii_lowercase();
    match name.as_str() {
        "p" => Some("p"),
        "h1" => Some("h1"),
        "h2" => Some("h2"),
        "h3" => Some("h3"),
        "h4" => Some("h4"),
        "h5" => Some("h5"),
        "h6" => Some("h6"),
        "blockquote" => Some("blockquote"),
        "pre" => Some("pre"),
        "ul" => Some("ul"),
        "ol" => Some("ol"),
        "table" => Some("table"),
        "details" => Some("details"),
        "footer" => Some("footer"),
        "tg-math-block" => Some("tg-math-block"),
        "tg-thinking" => Some("tg-thinking"),
        "hr" => Some("hr"),
        _ => None,
    }
}

fn find_matching_block_close(html: &str, after_open: usize, bname: &str) -> usize {
    let mut depth = 1usize;
    let mut i = after_open;
    let close_pat = format!("</{bname}>");
    while i < html.len() {
        let Some(rel_lt) = html[i..].find('<') else {
            return html.len();
        };
        let pos = i + rel_lt;
        let Some(rel_gt) = html[pos..].find('>') else {
            return html.len();
        };
        let tag_end = pos + rel_gt + 1;
        let raw_tag = &html[pos..tag_end];
        if raw_tag.eq_ignore_ascii_case(&close_pat) {
            depth -= 1;
            if depth == 0 {
                return tag_end;
            }
        } else if match_block_open_tag(raw_tag) == Some(bname) {
            depth += 1;
        }
        i = tag_end;
    }
    html.len()
}

fn push_loose_paragraphs(loose: &str, out: &mut Vec<String>) {
    let normalized = loose.replace("\r\n", "\n").replace("<br>", "<br/>");
    for part in normalized.split("\n\n") {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let with_br = trimmed.replace('\n', "<br/>");
        out.push(format!("<p>{with_br}</p>"));
    }
}

fn parse_html_tag_name_and_open(raw_tag: &str) -> (Option<String>, bool) {
    let trimmed = raw_tag.trim();
    if !trimmed.starts_with('<') || !trimmed.ends_with('>') {
        return (None, false);
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    let mut parts = inner.split_whitespace();
    let Some(name) = parts.next() else {
        return (None, false);
    };
    let name_clean = name.trim_end_matches('/').to_ascii_lowercase();
    let has_open_attr = parts.any(|p| p.eq_ignore_ascii_case("open"));
    (Some(name_clean), has_open_attr)
}

fn is_safe_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("tg://")
}

fn trim_trailing_br(s: &str) -> &str {
    let mut cur = s.trim();
    loop {
        if let Some(rest) = cur.strip_suffix("<br/>") {
            cur = rest.trim_end();
        } else if let Some(rest) = cur.strip_suffix("<br>") {
            cur = rest.trim_end();
        } else {
            break cur;
        }
    }
}
