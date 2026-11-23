use crate::acp::client::AcpClient;
use crate::acp::protocol::{ConfigOption, SessionSummary, SlashCommandInfo};
use crate::error::AppError;
use crate::markdown::escape_html;
use crate::security::SecretRedactor;
use crate::storage::BindingRecord;
use crate::telegram::types::{BotCommand, InlineKeyboardButton, InlineKeyboardMarkup};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

pub fn parse_slash_command(text: &str) -> Option<(String, String)> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let raw_cmd = parts.next()?.trim_start_matches('/');
    let cmd_base = raw_cmd.split('@').next().unwrap_or(raw_cmd).trim();
    if cmd_base.is_empty() {
        return None;
    }
    let args = parts.next().unwrap_or("").trim().to_owned();
    Some((cmd_base.to_ascii_lowercase(), args))
}

pub fn normalize_tg_command_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().trim_start_matches('/').chars() {
        let mapped = match ch {
            'A'..='Z' => ch.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' | '_' => ch,
            '-' => '_',
            _ => continue,
        };
        out.push(mapped);
        if out.len() >= 32 {
            break;
        }
    }
    out
}

pub fn build_bot_commands(dynamic: &[SlashCommandInfo]) -> Vec<BotCommand> {
    let core = [
        ("start", "Start & show remote status"),
        ("help", "Show all 1:1 agy commands"),
        ("new", "Start a new agy session (/new [path])"),
        ("resume", "Resume an existing agy session"),
        ("model", "Switch active model"),
        ("effort", "Switch thinking effort level"),
        ("mode", "Switch mode (default/accept-edits/auto/plan)"),
        ("stop", "Interrupt the active agent turn"),
        ("context", "Show live context token usage"),
        ("diff", "Show git diff in active workspace"),
        ("cwd", "View or change active directory"),
        ("adddir", "Add workspace directory"),
        ("verbose", "Detail level: low | medium | high"),
        ("table", "Table mode: auto | box | cards | image"),
        ("permissions", "Policy: auto | interactive | full"),
        ("file", "Download a host file to Telegram"),
        ("shell", "Run shell command directly on host"),
        ("status", "Show host, ACP, and session diagnostics"),
        ("mcp", "List configured MCP servers"),
        ("plugins", "List installed agy plugins"),
        ("usage", "Show agy account quota & usage"),
        ("login", "Sign in agy with Google OAuth"),
        ("logout", "Sign out agy session"),
    ];
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (cmd, desc) in core {
        seen.insert(cmd.to_owned());
        out.push(BotCommand {
            command: cmd.to_owned(),
            description: desc.to_owned(),
        });
    }
    for d in dynamic {
        let name = normalize_tg_command_name(&d.name);
        if name.is_empty() || seen.contains(&name) {
            continue;
        }
        seen.insert(name.clone());
        let desc: String = if d.description.trim().is_empty() {
            format!("Run /{name} in agy")
        } else {
            d.description.trim().chars().take(200).collect()
        };
        out.push(BotCommand {
            command: name,
            description: desc,
        });
        if out.len() >= 100 {
            break;
        }
    }
    out
}

pub fn render_help_html(dynamic: &[SlashCommandInfo]) -> String {
    let mut out = String::from(
        "<b>🤖 agy-tg — Antigravity CLI 1:1 Remote</b>\n\n\
        <b>Session &amp; Controls</b>\n\
        • <code>/new [path]</code> — New session (optional dir)\n\
        • <code>/resume</code> — Browse &amp; resume saved sessions\n\
        • <code>/model</code> · <code>/effort</code> · <code>/mode</code> — Live switchers\n\
        • <code>/stop</code> — Interrupt current turn (or react 🛑)\n\
        • <code>/context</code> — Live token window bar\n\n\
        <b>Workspace &amp; Host Tools</b>\n\
        • <code>/cwd [path]</code> · <code>/adddir &lt;path&gt;</code>\n\
        • <code>/diff [args]</code> — Git diff &amp; patch export\n\
        • <code>/file &lt;path&gt;</code> — Send file to Telegram\n\
        • <code>/shell &lt;cmd&gt;</code> or <code>!&lt;cmd&gt;</code> — Direct bash\n\n\
        <b>Rendering, Auth &amp; Security</b>\n\
        • <code>/verbose [low|medium|high]</code>\n\
        • <code>/table [auto|box|cards|image]</code>\n\
        • <code>/permissions [auto|interactive|full]</code>\n\
        • <code>/login</code> · <code>/logout</code> · <code>/status</code> · <code>/mcp</code> · <code>/plugins</code> · <code>/usage</code>\n",
    );
    if !dynamic.is_empty() {
        let names: Vec<String> = dynamic
            .iter()
            .take(15)
            .map(|c| format!("<code>/{}</code>", escape_html(&c.name)))
            .collect();
        out.push_str(&format!(
            "\n<b>Native agy Commands</b>\n{}",
            names.join(" · ")
        ));
    }
    out
}

pub fn render_config_keyboard(opt: &ConfigOption, prefix: &str) -> InlineKeyboardMarkup {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    for choice in &opt.options {
        let mark = if choice.value == opt.current_value {
            "✓ "
        } else {
            ""
        };
        row.push(InlineKeyboardButton::callback(
            format!("{mark}{}", choice.name),
            format!("cb:{prefix}:{}", choice.value),
        ));
        if row.len() == 2 || choice.name.len() > 20 {
            rows.push(std::mem::take(&mut row));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    InlineKeyboardMarkup {
        inline_keyboard: rows,
    }
}

pub fn render_resume_keyboard(
    sessions: &[SessionSummary],
    page: usize,
) -> (String, InlineKeyboardMarkup) {
    let per_page = 6usize;
    let total = sessions.len();
    let total_pages = total.div_ceil(per_page).max(1);
    let page = page.min(total_pages - 1);
    let start = page * per_page;
    let end = (start + per_page).min(total);

    let mut text = format!(
        "<b>📚 Saved agy Sessions</b> (page {}/{total_pages})\n",
        page + 1
    );
    let mut rows = Vec::new();
    for (idx, s) in sessions[start..end].iter().enumerate() {
        let num = start + idx + 1;
        let title = if s.title.trim().is_empty() {
            "Untitled session"
        } else {
            s.title.trim()
        };
        let short_id: String = s.session_id.chars().take(8).collect();
        text.push_str(&format!(
            "\n<b>{num}.</b> {} (<code>{}</code>)\n<i>{}</i>",
            escape_html(title),
            escape_html(&short_id),
            escape_html(&s.cwd)
        ));
        let btn_title: String = title.chars().take(26).collect();
        rows.push(vec![InlineKeyboardButton::callback(
            format!("{num}. {btn_title}"),
            format!("cb:resume:{}", s.session_id),
        )]);
    }

    let mut nav = Vec::new();
    if page > 0 {
        nav.push(InlineKeyboardButton::callback(
            "⬅️ Prev",
            format!("cb:resume_page:{}", page - 1),
        ));
    }
    if page + 1 < total_pages {
        nav.push(InlineKeyboardButton::callback(
            "Next ➡️",
            format!("cb:resume_page:{}", page + 1),
        ));
    }
    if !nav.is_empty() {
        rows.push(nav);
    }

    (
        text,
        InlineKeyboardMarkup {
            inline_keyboard: rows,
        },
    )
}

pub async fn run_host_command(
    cwd: &Path,
    program: &str,
    args: &[&str],
    timeout_secs: u64,
    redactor: &SecretRedactor,
) -> Result<(i32, String), AppError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| AppError::AcpRpc {
            code: -32001,
            message: format!("command timed out after {timeout_secs}s"),
        })??;
    let code = output.status.code().unwrap_or(-1);
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    let err = String::from_utf8_lossy(&output.stderr);
    if !err.trim().is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }
    Ok((code, redactor.redact(&combined)))
}

pub async fn collect_host_status(
    acp: &AcpClient,
    binding: &BindingRecord,
    model_label: &str,
    mode_label: &str,
) -> String {
    let alive = acp.is_alive().await;
    let info = acp.agent_info().await;
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
                .into()
        })
        .unwrap_or_else(|| "n/a".to_owned());
    let mem_line = read_mem_summary().unwrap_or_else(|| "n/a".to_owned());
    let disk_line = run_host_command(
        Path::new("/"),
        "df",
        &["-h", "/data"],
        5,
        &SecretRedactor::default(),
    )
    .await
    .ok()
    .and_then(|(_, out)| out.lines().nth(1).map(ToOwned::to_owned))
    .unwrap_or_else(|| "n/a".to_owned());

    let acp_str = match info {
        Some(i) if alive => format!("🟢 {} v{}", i.name, i.version),
        Some(i) => format!("🟡 {} v{} (standby)", i.name, i.version),
        None if alive => "🟢 Connected".to_owned(),
        None => "🔴 Disconnected (auto-reconnects)".to_owned(),
    };

    format!(
        "<b>🖥 Host &amp; ACP Status</b>\n\
        • <b>ACP:</b> {}\n\
        • <b>Session:</b> <code>{}</code>\n\
        • <b>CWD:</b> <code>{}</code>\n\
        • <b>Model:</b> <code>{}</code>\n\
        • <b>Mode:</b> <code>{}</code> · <b>Policy:</b> <code>{}</code>\n\
        • <b>Render:</b> verbose=<code>{}</code> · table=<code>{}</code>\n\
        • <b>Load:</b> <code>{}</code>\n\
        • <b>Memory:</b> <code>{}</code>\n\
        • <b>Disk /data:</b> <code>{}</code>",
        escape_html(&acp_str),
        escape_html(binding.session_id.as_deref().unwrap_or("none")),
        escape_html(&binding.cwd),
        escape_html(model_label),
        escape_html(mode_label),
        escape_html(binding.permission_policy.as_str()),
        escape_html(binding.verbosity.as_str()),
        escape_html(binding.table_mode.as_str()),
        escape_html(&load),
        escape_html(&mem_line),
        escape_html(&disk_line)
    )
}

fn read_mem_summary() -> Option<String> {
    let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next()?.parse().ok()?;
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest.split_whitespace().next()?.parse().ok()?;
        }
    }
    if total_kb == 0 {
        return None;
    }
    let used_gb = (total_kb.saturating_sub(avail_kb)) as f64 / (1024.0 * 1024.0);
    let total_gb = total_kb as f64 / (1024.0 * 1024.0);
    Some(format!("{used_gb:.1} / {total_gb:.1} GiB used"))
}

pub fn format_usage_html(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "<b>📈 agy Usage / Quota</b>\n<i>No quota data returned.</i>".to_owned();
    }

    struct UsageRow {
        metric: String,
        pct: f64,
        reset: String,
    }
    let mut groups: Vec<(String, Vec<UsageRow>)> = Vec::new();
    let mut parsed_any = false;
    let mut all_tsv = true;

    for line in trimmed.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 4 {
            all_tsv = false;
            break;
        }
        let Some(pct_num_s) = cols[2].trim().strip_suffix('%') else {
            all_tsv = false;
            break;
        };
        let Ok(pct) = pct_num_s.trim().parse::<f64>() else {
            all_tsv = false;
            break;
        };
        let group = cols[0].trim().to_owned();
        let metric = cols[1].trim().to_owned();
        let reset = format_usage_reset_time(cols[3].trim());
        let row = UsageRow { metric, pct, reset };
        if let Some((_, rows)) = groups.iter_mut().find(|(g, _)| *g == group) {
            rows.push(row);
        } else {
            groups.push((group, vec![row]));
        }
        parsed_any = true;
    }

    if !all_tsv || !parsed_any {
        let clipped: String = trimmed.chars().take(3400).collect();
        return format!(
            "<b>📈 agy Usage / Quota</b>\n<pre>{}</pre>",
            escape_html(&clipped)
        );
    }

    let mut out = String::from("<b>📈 agy Usage / Quota</b>");
    for (group, rows) in groups {
        out.push_str(&format!("\n\n<b>{}</b>", escape_html(&group)));
        for row in rows {
            let bar = render_usage_bar(row.pct);
            let pct_label = if (row.pct - row.pct.round()).abs() < 0.05 {
                format!("{:.0}%", row.pct.round())
            } else {
                format!("{:.1}%", row.pct)
            };
            out.push_str(&format!(
                "\n• <b>{}:</b> <code>[{bar}]</code> <b>{pct_label}</b>",
                escape_html(&row.metric)
            ));
            if !row.reset.is_empty() {
                out.push_str(&format!(
                    "\n  Reset: <code>{}</code>",
                    escape_html(&row.reset)
                ));
            }
        }
    }
    out
}

fn render_usage_bar(pct: f64) -> String {
    let width = 16usize;
    let filled = ((pct / 100.0) * width as f64)
        .round()
        .clamp(0.0, width as f64) as usize;
    let empty = width - filled;
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

fn format_usage_reset_time(iso: &str) -> String {
    let trimmed = iso.trim();
    if let Some((date, rest)) = trimmed.split_once('T')
        && trimmed.ends_with('Z')
    {
        let hm: String = rest
            .trim_end_matches('Z')
            .split('.')
            .next()
            .unwrap_or("")
            .chars()
            .take(5)
            .collect();
        if !hm.is_empty() {
            return format!("{date} {hm} UTC");
        }
    }
    trimmed.to_owned()
}
