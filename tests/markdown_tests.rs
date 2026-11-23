use agy_tg::config::TableMode;
use agy_tg::markdown::chunker::{chunk_telegram_html, utf16_len};
use agy_tg::markdown::{
    RenderOptions, format_context_bar, format_plan_checklist, format_thinking_block,
    format_tool_block, render_markdown_to_telegram, strip_html_tags,
};

#[test]
fn test_rich_commonmark_gfm_and_alerts() {
    let md = r#"# Deployment Summary

Hello **world**, *italic*, ~~old~~, `inline_code`, and ||secret_token||.
Safe [Docs](https://antigravity.google/docs) and unsafe [XSS](javascript:alert(1)).

- [x] Compile Rust binary
- [ ] Enable service
  1. First item
  2. Second item

> [!WARNING]
> Check `settings.json` before switching to `full` mode.

```rust
fn main() {
    println!("<script>&ok</script>");
}
```
"#;

    let rendered = render_markdown_to_telegram(md, &RenderOptions::default());
    assert_eq!(rendered.html_chunks.len(), 1);
    let html = &rendered.html_chunks[0];
    assert!(html.contains("<b><u>Deployment Summary</u></b>"));
    assert!(html.contains("<b>world</b>"));
    assert!(html.contains("<i>italic</i>"));
    assert!(html.contains("<s>old</s>"));
    assert!(html.contains("<code>inline_code</code>"));
    assert!(html.contains("<tg-spoiler>secret_token</tg-spoiler>"));
    assert!(html.contains("<a href=\"https://antigravity.google/docs\">Docs</a>"));
    assert!(!html.contains("javascript:"));
    assert!(html.contains("☑️ Compile Rust binary"));
    assert!(html.contains("☐ Enable service"));
    assert!(html.contains("1. First item"));
    assert!(html.contains("⚠️ <b>Warning</b>"));
    assert!(html.contains("<pre><code class=\"language-rust\">"));
    assert!(html.contains("&lt;script&gt;&amp;ok&lt;/script&gt;"));

    let thinking = format_thinking_block("Analyzing <tag> & checking", true);
    assert!(thinking.starts_with("<blockquote expandable>💭 <b>Thinking</b>"));
    let tool = format_tool_block("run_command", "completed", Some("cargo test"), true);
    assert!(tool.contains("✅ <b>run_command</b>"));
    let plan = format_plan_checklist(&[
        ("Step A".to_owned(), "completed".to_owned()),
        ("Step B".to_owned(), "in_progress".to_owned()),
    ]);
    assert!(plan.contains("✅ Step A"));
    assert!(plan.contains("🔄 Step B"));
    let bar = format_context_bar(524_288, 1_048_576);
    assert!(bar.contains("50.0%"));
}

#[test]
fn test_narrow_table_box_drawing_with_unicode_and_emoji() {
    let md = "| Kota | Status | Skor |\n| :--- | :---: | ---: |\n| Jakarta 🚀 | Aktif | 98 |\n| 東京 | OK | 100 |\n";
    let rendered = render_markdown_to_telegram(
        md,
        &RenderOptions {
            table_mode: TableMode::Auto,
            max_box_width: 48,
            max_utf16: 3950,
        },
    );
    assert_eq!(rendered.tables.len(), 1);
    let html = &rendered.html_chunks[0];
    assert!(html.contains("<pre>┌"));
    assert!(html.contains("┬"));
    assert!(html.contains("└"));
    assert!(html.contains("Jakarta 🚀"));
    assert!(html.contains("東京"));
}

#[test]
fn test_wide_table_auto_switches_to_cards_preserving_links_and_code() {
    let md = "| Service | Endpoint | Region | Latency | Status | Owner |\n\
| --- | --- | --- | --- | --- | --- |\n\
| `api-gateway` | [prod](https://example.com) | ap-southeast-1 | 18ms | Healthy | Platform Core Team |\n\
| `worker-rust` | internal://queue | us-east-1 | 4ms | Active | Runtime Infra Group |\n";

    let rendered = render_markdown_to_telegram(
        md,
        &RenderOptions {
            table_mode: TableMode::Auto,
            max_box_width: 48,
            max_utf16: 3950,
        },
    );
    assert_eq!(rendered.tables.len(), 1);
    assert_eq!(rendered.tables[0].headers.len(), 6);
    let html = &rendered.html_chunks[0];
    assert!(html.contains("<blockquote><b>1. <code>api-gateway</code></b>"));
    assert!(html.contains("<a href=\"https://example.com\">prod</a>"));
    assert!(html.contains("• <i>Owner</i>: Platform Core Team"));
    assert!(!html.contains("<pre>┌"));
}

#[test]
fn test_forced_table_modes() {
    let md = "| A | B |\n| - | - |\n| 1 | 2 |\n";
    let cards = render_markdown_to_telegram(
        md,
        &RenderOptions {
            table_mode: TableMode::Cards,
            ..Default::default()
        },
    );
    assert!(cards.html_chunks[0].contains("<blockquote><b>1. 1</b>"));

    let forced_box = render_markdown_to_telegram(
        md,
        &RenderOptions {
            table_mode: TableMode::Box,
            max_box_width: 24,
            ..Default::default()
        },
    );
    assert!(forced_box.html_chunks[0].contains("<pre>┌"));

    let img = render_markdown_to_telegram(
        md,
        &RenderOptions {
            table_mode: TableMode::Image,
            ..Default::default()
        },
    );
    assert!(img.html_chunks[0].contains("🖼 <b>Table (1 rows × 2 cols)</b>"));
}

#[cfg(feature = "table-image")]
#[test]
fn test_table_png_rendering() {
    let md = "| Komponen | Memori | Latency | Status |\n| --- | ---: | ---: | :---: |\n| agy-tg | 11 MB | 4 ms | ✅ Ready |\n| agy acp | 42 MB | 18 ms | 🟢 Active |\n";
    let rendered = render_markdown_to_telegram(md, &RenderOptions::default());
    assert_eq!(rendered.tables.len(), 1);
    let png = agy_tg::markdown::table_image::render_table_png(&rendered.tables[0]).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(png.len() > 1024);
}

#[test]
fn test_utf16_chunker_with_large_code_blocks_and_surrogates() {
    let big_code = "let val = 42;\n".repeat(750);
    let emojis = "🚀".repeat(2400);
    let html = format!(
        "<blockquote><b>Header</b>\n<pre><code class=\"language-rust\">{big_code}</code></pre>\n{emojis}</blockquote>"
    );
    let chunks = chunk_telegram_html(&html, 3950);
    assert!(chunks.len() >= 3);
    for chunk in &chunks {
        assert!(utf16_len(chunk) <= 3950);
        let open_bq = chunk.matches("<blockquote").count();
        let close_bq = chunk.matches("</blockquote>").count();
        assert_eq!(open_bq, close_bq, "unbalanced blockquote in chunk: {chunk}");
        let open_b = chunk.matches("<b>").count();
        let close_b = chunk.matches("</b>").count();
        assert_eq!(open_b, close_b, "unbalanced <b> in chunk: {chunk}");
        let open_pre = chunk.matches("<pre>").count();
        let close_pre = chunk.matches("</pre>").count();
        assert_eq!(open_pre, close_pre, "unbalanced <pre> in chunk: {chunk}");
    }
    let stripped = strip_html_tags(&chunks[0]);
    assert!(!stripped.contains("<pre>"));
}

#[test]
fn test_chunker_ampersand_before_multibyte_utf8() {
    let tricky = "& ab│def │ &xyz─qrst │ &1234567890│more │ text ".repeat(40);
    let html = format!("<b>Header</b>\n<pre>{tricky}</pre>");
    let chunks = chunk_telegram_html(&html, 256);
    assert!(chunks.len() > 2);
    for c in &chunks {
        assert!(utf16_len(c) <= 256);
        assert_eq!(c.matches("<pre>").count(), c.matches("</pre>").count());
    }
}

#[test]
fn test_details_summary_top_level_and_nested_in_blockquote() {
    let md = "<details>\n<summary>Tap to inspect</summary>\n\nHidden **markdown** body.\n\n</details>\n\n> [!TIP]\n> Parent tip\n> <details><summary>Sub-detail</summary>Inner note</details>";
    let rendered = render_markdown_to_telegram(md, &RenderOptions::default());
    let joined = rendered.html_chunks.join("\n");
    assert!(!joined.contains("&lt;details&gt;"));
    assert!(!joined.contains("&lt;summary&gt;"));
    assert!(joined.contains("<blockquote expandable><b>Tap to inspect</b>"));
    assert!(joined.contains("<b>markdown</b>"));
    assert!(joined.contains("<tg-spoiler><b>Sub-detail</b>"));
    let tip_pos = joined.find("💡 <b>Tip</b>").unwrap();
    let tail_after_tip = &joined[tip_pos..];
    assert!(!tail_after_tip.contains("<blockquote>"));
}

#[test]
fn test_tail_chars_word_boundary_and_fence_safety() {
    let sample = "alpha bravo charlie delta echo foxtrot";
    let truncated = agy_tg::telegram::streamer::tail_chars(sample, 16);
    assert!(truncated.starts_with('…'));
    assert!(truncated == "…foxtrot" || truncated == "…echo foxtrot");

    let md = "Intro paragraph before code.\n```rust\nfn first_line() {}\nfn second_line() {}\nfn third_line() { let x = 1; }\n```\nTrailing prose should stay outside code.";
    let tailed = agy_tg::telegram::streamer::tail_markdown_fence_safe(md, 70);
    assert!(tailed.contains("```rust"));
    let rendered = render_markdown_to_telegram(&tailed, &RenderOptions::default());
    let joined = rendered.html_chunks.join("\n");
    let pre_close = joined.find("</pre>").unwrap();
    let prose = joined
        .find("Trailing prose should stay outside code.")
        .unwrap();
    assert!(prose > pre_close);
}
