use crate::error::AppError;
use crate::markdown::table::{CapturedTable, TableAlignment, display_width, wrap_cell_text};
use resvg::{tiny_skia, usvg};
use std::sync::{Arc, OnceLock};

static FONT_DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

fn font_database() -> Arc<usvg::fontdb::Database> {
    Arc::clone(FONT_DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }))
}

pub fn render_table_png(table: &CapturedTable) -> Result<Vec<u8>, AppError> {
    let ncols = table
        .headers
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    if ncols == 0 {
        return Err(AppError::Config("cannot render empty table".to_owned()));
    }

    let mut col_chars = vec![6usize; ncols];
    for (idx, h) in table.headers.iter().enumerate() {
        col_chars[idx] = col_chars[idx].max(display_width(h.trim()).clamp(6, 36));
    }
    for row in &table.rows {
        for (idx, cell) in row.iter().enumerate() {
            if idx < ncols {
                col_chars[idx] = col_chars[idx].max(display_width(cell.trim()).clamp(6, 36));
            }
        }
    }

    let char_px = 8.4f32;
    let pad_x = 14.0f32;
    let pad_y = 10.0f32;
    let line_h = 19.0f32;
    let outer_pad = 16.0f32;

    let col_widths: Vec<f32> = col_chars
        .iter()
        .map(|&chars| chars as f32 * char_px + pad_x * 2.0)
        .collect();
    let table_w: f32 = col_widths.iter().sum();

    let wrap_row = |cells: &[String]| -> Vec<Vec<String>> {
        (0..ncols)
            .map(|c| {
                let raw = cells.get(c).map(|s| s.trim()).unwrap_or("");
                wrap_cell_text(raw, col_chars[c])
            })
            .collect()
    };

    let header_wrapped = wrap_row(&table.headers);
    let header_lines = header_wrapped
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(1)
        .max(1);
    let header_h = header_lines as f32 * line_h + pad_y * 2.0;

    let mut body_wrapped = Vec::with_capacity(table.rows.len());
    let mut row_heights = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let w = wrap_row(row);
        let nlines = w.iter().map(Vec::len).max().unwrap_or(1).max(1);
        row_heights.push(nlines as f32 * line_h + pad_y * 2.0);
        body_wrapped.push(w);
    }

    let body_h: f32 = row_heights.iter().sum();
    let total_w = table_w + outer_pad * 2.0;
    let total_h = header_h + body_h + outer_pad * 2.0;

    let mut svg = String::with_capacity(4096);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total_w}\" height=\"{total_h}\" viewBox=\"0 0 {total_w} {total_h}\">"
    ));
    svg.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{total_w}\" height=\"{total_h}\" fill=\"#1a1b26\"/>"
    ));
    svg.push_str(&format!(
        "<rect x=\"{outer_pad}\" y=\"{outer_pad}\" width=\"{table_w}\" height=\"{}\" rx=\"8\" fill=\"#1f2335\" stroke=\"#3b4261\" stroke-width=\"1.5\"/>",
        header_h + body_h
    ));
    svg.push_str(&format!(
        "<rect x=\"{outer_pad}\" y=\"{outer_pad}\" width=\"{table_w}\" height=\"{header_h}\" rx=\"8\" fill=\"#24283b\"/>"
    ));

    let mut y = outer_pad + header_h;
    for (r_idx, rh) in row_heights.iter().enumerate() {
        let fill = if r_idx % 2 == 0 { "#1a1b26" } else { "#1f2335" };
        svg.push_str(&format!(
            "<rect x=\"{}\" y=\"{y}\" width=\"{}\" height=\"{rh}\" fill=\"{fill}\"/>",
            outer_pad + 1.0,
            table_w - 2.0
        ));
        svg.push_str(&format!(
            "<line x1=\"{outer_pad}\" y1=\"{y}\" x2=\"{}\" y2=\"{y}\" stroke=\"#292e42\" stroke-width=\"1\"/>",
            outer_pad + table_w
        ));
        y += rh;
    }

    let mut x_div = outer_pad;
    for w in &col_widths[..col_widths.len().saturating_sub(1)] {
        x_div += w;
        svg.push_str(&format!(
            "<line x1=\"{x_div}\" y1=\"{outer_pad}\" x2=\"{x_div}\" y2=\"{}\" stroke=\"#292e42\" stroke-width=\"1\"/>",
            outer_pad + header_h + body_h
        ));
    }

    svg.push_str(&format!(
        "<line x1=\"{outer_pad}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#7aa2f7\" stroke-width=\"1.5\"/>",
        outer_pad + header_h,
        outer_pad + table_w,
        outer_pad + header_h
    ));

    let font_family = "DejaVu Sans Mono, Noto Sans Mono CJK SC, monospace";
    let mut x = outer_pad;
    for (c_idx, cw) in col_widths.iter().enumerate() {
        let align = table
            .alignments
            .get(c_idx)
            .copied()
            .unwrap_or(TableAlignment::Left);
        for (l_idx, line) in header_wrapped[c_idx].iter().enumerate() {
            let (tx, anchor) = text_anchor_x(x, *cw, pad_x, align);
            let ty = outer_pad + pad_y + 13.5 + l_idx as f32 * line_h;
            svg.push_str(&format!(
                "<text x=\"{tx}\" y=\"{ty}\" text-anchor=\"{anchor}\" font-family=\"{font_family}\" font-size=\"13\" font-weight=\"bold\" fill=\"#7aa2f7\">{}</text>",
                escape_xml(line)
            ));
        }
        x += cw;
    }

    let mut row_y = outer_pad + header_h;
    for (r_idx, wrapped_row) in body_wrapped.iter().enumerate() {
        let mut cx = outer_pad;
        for (c_idx, cw) in col_widths.iter().enumerate() {
            let align = table
                .alignments
                .get(c_idx)
                .copied()
                .unwrap_or(TableAlignment::Left);
            for (l_idx, line) in wrapped_row[c_idx].iter().enumerate() {
                let (tx, anchor) = text_anchor_x(cx, *cw, pad_x, align);
                let ty = row_y + pad_y + 13.5 + l_idx as f32 * line_h;
                svg.push_str(&format!(
                    "<text x=\"{tx}\" y=\"{ty}\" text-anchor=\"{anchor}\" font-family=\"{font_family}\" font-size=\"13\" fill=\"#c0caf5\">{}</text>",
                    escape_xml(line)
                ));
            }
            cx += cw;
        }
        row_y += row_heights[r_idx];
    }

    svg.push_str("</svg>");

    let opt = usvg::Options {
        fontdb: font_database(),
        font_family: "DejaVu Sans Mono".to_owned(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &opt)
        .map_err(|e| AppError::Config(format!("failed to parse table svg: {e}")))?;

    let scale = 2.0f32;
    let px_w = ((tree.size().width() * scale).ceil() as u32).clamp(64, 4096);
    let px_h = ((tree.size().height() * scale).ceil() as u32).clamp(64, 4096);
    let mut pixmap = tiny_skia::Pixmap::new(px_w, px_h)
        .ok_or_else(|| AppError::Config("failed to allocate table png pixmap".to_owned()))?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
        .encode_png()
        .map_err(|e| AppError::Config(format!("failed to encode table png: {e}")))
}

fn text_anchor_x(col_x: f32, col_w: f32, pad_x: f32, align: TableAlignment) -> (f32, &'static str) {
    match align {
        TableAlignment::Left => (col_x + pad_x, "start"),
        TableAlignment::Center => (col_x + col_w / 2.0, "middle"),
        TableAlignment::Right => (col_x + col_w - pad_x, "end"),
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
