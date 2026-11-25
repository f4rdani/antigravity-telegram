use crate::config::TableMode;
use crate::markdown::escape_html;
use serde::{Deserialize, Serialize};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableAlignment {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedTable {
    pub id: String,
    pub headers: Vec<String>,
    pub html_headers: Vec<String>,
    pub alignments: Vec<TableAlignment>,
    pub rows: Vec<Vec<String>>,
    pub html_rows: Vec<Vec<String>>,
}

impl CapturedTable {
    pub fn new(
        headers: Vec<String>,
        html_headers: Vec<String>,
        alignments: Vec<TableAlignment>,
        rows: Vec<Vec<String>>,
        html_rows: Vec<Vec<String>>,
    ) -> Self {
        let id = compute_table_id(&headers, &rows);
        Self {
            id,
            headers,
            html_headers,
            alignments,
            rows,
            html_rows,
        }
    }
}

fn compute_table_id(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for h in headers {
        hash = fnv1a_update(hash, h.as_bytes());
        hash = fnv1a_update(hash, &[0x1f]);
    }
    hash = fnv1a_update(hash, &[0x1e]);
    for row in rows {
        for cell in row {
            hash = fnv1a_update(hash, cell.as_bytes());
            hash = fnv1a_update(hash, &[0x1f]);
        }
        hash = fnv1a_update(hash, &[0x1e]);
    }
    format!("{hash:016x}")
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub fn render_table(table: &CapturedTable, mode: TableMode, max_box_width: usize) -> String {
    match mode {
        TableMode::Rich | TableMode::Auto => {
            if let Some(boxed) = render_box_table(table, max_box_width, false) {
                boxed
            } else {
                render_card_table(table)
            }
        }
        TableMode::Box => {
            render_box_table(table, max_box_width, true).unwrap_or_else(|| render_card_table(table))
        }
        TableMode::Cards => render_card_table(table),
        TableMode::Image => render_image_summary(table),
    }
}

pub fn render_box_table(
    table: &CapturedTable,
    max_width: usize,
    force_wrap: bool,
) -> Option<String> {
    let ncols = table
        .headers
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return None;
    }

    let mut natural = vec![1usize; ncols];
    for (idx, h) in table.headers.iter().enumerate() {
        natural[idx] = natural[idx].max(display_width(h.trim()));
    }
    for row in &table.rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx < ncols {
                natural[idx] = natural[idx].max(display_width(cell.trim()));
            }
        }
    }

    let chrome = 3 * ncols + 1;
    let total_natural: usize = natural.iter().sum::<usize>() + chrome;

    let widths = if total_natural <= max_width {
        natural
    } else {
        if max_width <= chrome + ncols * 3 {
            if !force_wrap {
                return None;
            }
            vec![4usize; ncols]
        } else {
            let budget = max_width - chrome;
            let mut min_needed = vec![3usize; ncols];
            for (idx, h) in table.headers.iter().enumerate() {
                let longest_word = h.split_whitespace().map(display_width).max().unwrap_or(3);
                min_needed[idx] = min_needed[idx].max(longest_word.min(10));
            }
            let min_sum: usize = min_needed.iter().sum();
            if !force_wrap && min_sum > budget {
                return None;
            }
            allocate_widths(&natural, &min_needed, budget, force_wrap)?
        }
    };

    let mut lines = Vec::new();
    lines.push(draw_border('┌', '┬', '┐', &widths));
    lines.extend(render_wrapped_row(
        &table.headers,
        &widths,
        &table.alignments,
    ));
    if !table.rows.is_empty() {
        lines.push(draw_border('├', '┼', '┤', &widths));
        for row in &table.rows {
            lines.extend(render_wrapped_row(row, &widths, &table.alignments));
        }
    }
    lines.push(draw_border('└', '┴', '┘', &widths));

    Some(format!("<pre>{}</pre>", escape_html(&lines.join("\n"))))
}

fn allocate_widths(
    natural: &[usize],
    min_needed: &[usize],
    budget: usize,
    force_wrap: bool,
) -> Option<Vec<usize>> {
    let ncols = natural.len();
    let mut widths = natural.to_vec();
    let mut current: usize = widths.iter().sum();
    while current > budget {
        let mut best_idx = None;
        let mut best_excess = 0usize;
        for i in 0..ncols {
            let floor = if force_wrap { 4 } else { min_needed[i] };
            if widths[i] > floor {
                let excess = widths[i] - floor;
                if excess > best_excess {
                    best_excess = excess;
                    best_idx = Some(i);
                }
            }
        }
        match best_idx {
            Some(idx) => {
                widths[idx] -= 1;
                current -= 1;
            }
            None => {
                if !force_wrap {
                    return None;
                }
                break;
            }
        }
    }
    Some(widths)
}

fn draw_border(left: char, mid: char, right: char, widths: &[usize]) -> String {
    let mut s = String::new();
    s.push(left);
    for (idx, &w) in widths.iter().enumerate() {
        for _ in 0..(w + 2) {
            s.push('─');
        }
        if idx + 1 < widths.len() {
            s.push(mid);
        }
    }
    s.push(right);
    s
}

fn render_wrapped_row(
    cells: &[String],
    widths: &[usize],
    alignments: &[TableAlignment],
) -> Vec<String> {
    let wrapped_cols: Vec<Vec<String>> = widths
        .iter()
        .enumerate()
        .map(|(idx, &w)| {
            let raw = cells.get(idx).map(|s| s.trim()).unwrap_or("");
            wrap_cell_text(raw, w)
        })
        .collect();

    let max_lines = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut out = Vec::with_capacity(max_lines);
    for line_idx in 0..max_lines {
        let mut row_str = String::new();
        row_str.push('│');
        for (col_idx, &w) in widths.iter().enumerate() {
            let seg = wrapped_cols[col_idx]
                .get(line_idx)
                .map(String::as_str)
                .unwrap_or("");
            let align = alignments
                .get(col_idx)
                .copied()
                .unwrap_or(TableAlignment::Left);
            row_str.push(' ');
            row_str.push_str(&pad_aligned(seg, w, align));
            row_str.push(' ');
            row_str.push('│');
        }
        out.push(row_str);
    }
    out
}

pub fn wrap_cell_text(text: &str, max_width: usize) -> Vec<String> {
    let limit = max_width.max(1);
    let clean = text.replace('\n', " ");
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0usize;

    for word in trimmed.split_whitespace() {
        let word_w = display_width(word);
        if cur_w == 0 {
            if word_w <= limit {
                current.push_str(word);
                cur_w = word_w;
            } else {
                for piece in split_hard(word, limit) {
                    if !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                    }
                    cur_w = display_width(&piece);
                    current = piece;
                }
            }
        } else if cur_w + 1 + word_w <= limit {
            current.push(' ');
            current.push_str(word);
            cur_w += 1 + word_w;
        } else {
            lines.push(std::mem::take(&mut current));
            if word_w <= limit {
                current.push_str(word);
                cur_w = word_w;
            } else {
                let pieces = split_hard(word, limit);
                let last_idx = pieces.len().saturating_sub(1);
                for (i, piece) in pieces.into_iter().enumerate() {
                    if i < last_idx {
                        lines.push(piece);
                    } else {
                        cur_w = display_width(&piece);
                        current = piece;
                    }
                }
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

fn split_hard(word: &str, max_w: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;
    for ch in word.chars() {
        let cw = ch.width().unwrap_or(0);
        if cur_w > 0 && cur_w + cw > max_w {
            out.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        cur.push(ch);
        cur_w += cw;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn pad_aligned(text: &str, width: usize, align: TableAlignment) -> String {
    let w = display_width(text);
    if w >= width {
        return text.to_owned();
    }
    let pad = width - w;
    match align {
        TableAlignment::Left => format!("{text}{}", " ".repeat(pad)),
        TableAlignment::Right => format!("{}{text}", " ".repeat(pad)),
        TableAlignment::Center => {
            let left = pad / 2;
            let right = pad - left;
            format!("{}{text}{}", " ".repeat(left), " ".repeat(right))
        }
    }
}

pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

pub fn render_card_table(table: &CapturedTable) -> String {
    if table.rows.is_empty() && table.headers.is_empty() {
        return String::new();
    }
    if table.rows.is_empty() {
        let hdrs = table
            .html_headers
            .iter()
            .map(|h| format!("<b>{h}</b>"))
            .collect::<Vec<_>>()
            .join(" │ ");
        return format!("<blockquote>📊 {hdrs}</blockquote>");
    }

    let mut cards = Vec::with_capacity(table.rows.len());
    for (row_idx, html_row) in table.html_rows.iter().enumerate() {
        let mut lines = Vec::new();
        let first_val = html_row
            .first()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("—");
        lines.push(format!("<b>{}. {first_val}</b>", row_idx + 1));
        for col_idx in 1..table.headers.len().max(html_row.len()) {
            let hdr = table
                .headers
                .get(col_idx)
                .map(|s| escape_html(s.trim()))
                .unwrap_or_else(|| format!("Col {}", col_idx + 1));
            let val = html_row
                .get(col_idx)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("—");
            lines.push(format!("• <i>{hdr}</i>: {val}"));
        }
        cards.push(format!("<blockquote>{}</blockquote>", lines.join("\n")));
    }
    cards.join("\n")
}

fn render_image_summary(table: &CapturedTable) -> String {
    let hdr = table
        .headers
        .iter()
        .map(|h| escape_html(h.trim()))
        .collect::<Vec<_>>()
        .join(" | ");
    format!(
        "<blockquote>🖼 <b>Table ({} rows × {} cols)</b>\n<code>{hdr}</code></blockquote>",
        table.rows.len(),
        table.headers.len()
    )
}
