#[derive(Debug, Clone)]
struct OpenTag {
    name: String,
    open_html: String,
}

impl OpenTag {
    fn close_html(&self) -> String {
        format!("</{}>", self.name)
    }
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn chunk_telegram_html(html: &str, max_utf16: usize) -> Vec<String> {
    let trimmed = html.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let budget = max_utf16.max(256);
    if utf16_len(trimmed) <= budget {
        return vec![trimmed.to_owned()];
    }

    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut cur_utf16 = 0usize;
    let mut stack: Vec<OpenTag> = Vec::new();
    let mut last_break: Option<(usize, Vec<OpenTag>)> = None;

    let bytes = trimmed.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let token_end = next_token_end(trimmed, i);
        let token = &trimmed[i..token_end];
        let is_tag = token.starts_with('<') && token.ends_with('>');

        let mut prospective_stack = stack.clone();
        if is_tag {
            apply_tag_to_stack(token, &mut prospective_stack);
        }
        let close_cost: usize = prospective_stack
            .iter()
            .rev()
            .map(|t| utf16_len(&t.close_html()))
            .sum();
        let tok_utf16 = utf16_len(token);

        if cur_utf16 + tok_utf16 + close_cost > budget && !current.is_empty() {
            let (split_byte, split_stack) = if let Some((pos, st)) = last_break.take()
                && pos > 0
            {
                (pos, st)
            } else {
                (current.len(), stack.clone())
            };

            let head = current[..split_byte].trim_end();
            let tail = current[split_byte..].trim_start().to_owned();
            let mut finalized = head.to_owned();
            for t in split_stack.iter().rev() {
                finalized.push_str(&t.close_html());
            }
            if !finalized.trim().is_empty() {
                chunks.push(finalized);
            }

            current.clear();
            cur_utf16 = 0;
            stack = split_stack;
            for t in &stack {
                current.push_str(&t.open_html);
                cur_utf16 += utf16_len(&t.open_html);
            }
            if !tail.is_empty() {
                current.push_str(&tail);
                cur_utf16 += utf16_len(&tail);
                stack = recompute_stack(&current);
            }
            last_break = None;

            if cur_utf16 + tok_utf16 + close_cost > budget {
                let mut flush = current.trim_end().to_owned();
                for t in stack.iter().rev() {
                    flush.push_str(&t.close_html());
                }
                if !flush.trim().is_empty() {
                    chunks.push(flush);
                }
                current.clear();
                cur_utf16 = 0;
                for t in &stack {
                    current.push_str(&t.open_html);
                    cur_utf16 += utf16_len(&t.open_html);
                }
            }
        }

        current.push_str(token);
        cur_utf16 += tok_utf16;
        if is_tag {
            stack = prospective_stack;
        } else if token == "\n" || token == " " {
            last_break = Some((current.len(), stack.clone()));
        }

        i = token_end;
    }

    let final_trim = current.trim();
    if !final_trim.is_empty() {
        let mut finalized = final_trim.to_owned();
        for t in stack.iter().rev() {
            if !finalized.ends_with(&t.close_html()) {
                finalized.push_str(&t.close_html());
            }
        }
        chunks.push(finalized);
    }

    chunks
}

fn next_token_end(s: &str, start: usize) -> usize {
    let rest = &s[start..];
    if rest.starts_with('<')
        && let Some(end) = rest.find('>')
    {
        return start + end + 1;
    }
    if rest.starts_with('&') {
        for (i, ch) in rest.char_indices().skip(1) {
            if ch == ';' {
                return start + i + 1;
            }
            if (ch != '#' && !ch.is_ascii_alphanumeric()) || i >= 12 {
                break;
            }
        }
    }
    let ch = rest.chars().next().unwrap();
    start + ch.len_utf8()
}

fn apply_tag_to_stack(tag: &str, stack: &mut Vec<OpenTag>) {
    let inner = tag.trim_start_matches('<').trim_end_matches('>').trim();
    if inner.is_empty() || inner.ends_with('/') {
        return;
    }
    if let Some(close_name) = inner.strip_prefix('/') {
        let name = close_name.split_whitespace().next().unwrap_or("");
        if let Some(pos) = stack.iter().rposition(|t| t.name == name) {
            stack.truncate(pos);
        }
        return;
    }
    let name = inner.split_whitespace().next().unwrap_or("");
    if !name.is_empty() {
        stack.push(OpenTag {
            name: name.to_owned(),
            open_html: tag.to_owned(),
        });
    }
}

fn recompute_stack(html: &str) -> Vec<OpenTag> {
    let mut stack = Vec::new();
    let mut i = 0usize;
    while i < html.len() {
        let end = next_token_end(html, i);
        let tok = &html[i..end];
        if tok.starts_with('<') && tok.ends_with('>') {
            apply_tag_to_stack(tok, &mut stack);
        }
        i = end;
    }
    stack
}
