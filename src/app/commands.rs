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
        ("settings", "Unified settings control panel"),
        ("topics", "Manage project topics & message caps"),
        ("project", "Create or switch project topic"),
        ("rename", "Rename current project topic"),
        ("deltopic", "Delete current project topic"),
        ("new", "Start a new agy session (/new [path])"),
        ("resume", "Resume an existing agy session"),
        ("compact", "Compact active session context"),
        ("model", "Switch active model"),
        ("effort", "Switch thinking effort level"),
        ("mode", "Switch mode (default/accept-edits/auto/plan)"),
        ("stop", "Interrupt the active agent turn"),
        ("context", "Show live context token usage"),
        ("diff", "Show git diff in active workspace"),
        ("cwd", "View or change active directory"),
        ("adddir", "Add workspace directory"),
        ("verbose", "Detail level: low | medium | high"),
        ("table", "Table mode: rich | auto | box | cards | image"),
        ("permissions", "Policy: auto | interactive | full"),
        (
            "autodelete",
            "Auto-delete settings/info cards (secs or off)",
        ),
        ("msglimit", "Per-topic max message limit (default 100)"),
        ("file", "Send a host file or media to Telegram"),
        ("shell", "Run shell command directly on host"),
        ("status", "Show host, ACP, and session diagnostics"),
        ("mcp", "List configured MCP servers"),
        ("plugins", "List installed agy plugins"),
        ("usage", "Show agy account quota & usage"),
        ("audit", "Show recent security audit log"),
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
        "<h3>🤖 agy-tg — Antigravity CLI 1:1 Remote</h3>        <p><b>Projects &amp; Topics (Sidebar)</b><br/>        • <code>/project &lt;name_or_path&gt;</code> — Create project topic &amp; bind workspace<br/>        • <code>/rename [name]</code> — Rename topic (or interactive)<br/>        • <code>/topics</code> — List topics &amp; message counts<br/>        • <code>/deltopic</code> — Delete current project topic</p>        <p><b>Session &amp; Controls</b><br/>        • <code>/new [path]</code> — New session (optional dir)<br/>        • <code>/resume</code> — Browse &amp; resume saved sessions<br/>        • <code>/settings</code> — Unified control panel<br/>        • <code>/model</code> · <code>/effort</code> · <code>/mode</code> · <code>/compact</code><br/>        • <code>/stop</code> — Interrupt current turn (or react 🛑)<br/>        • <code>/context</code> — Live token window bar</p>        <p><b>Workspace &amp; Host Tools</b><br/>        • <code>/cwd [path]</code> · <code>/adddir &lt;path&gt;</code><br/>        • <code>/diff [args]</code> — Git diff &amp; patch export<br/>        • <code>/file [--photo|--video|--audio|--voice|--animation] &lt;path&gt;</code> — Send file to Telegram<br/>        • <code>/shell &lt;cmd&gt;</code> or <code>!&lt;cmd&gt;</code> — Direct bash</p>        <p><b>Rendering, Auth &amp; Security</b><br/>        • <code>/verbose [low|medium|high]</code><br/>        • <code>/table [rich|auto|box|cards|image]</code><br/>        • <code>/permissions [auto|interactive|full]</code><br/>        • <code>/autodelete [off|secs]</code> · <code>/msglimit [off|count]</code><br/>        • <code>/login</code> · <code>/logout</code> · <code>/status</code> · <code>/mcp</code> · <code>/plugins</code> · <code>/usage</code> · <code>/audit</code></p>",
    );
    if !dynamic.is_empty() {
        let names: Vec<String> = dynamic
            .iter()
            .take(15)
            .map(|c| format!("<code>/{}</code>", escape_html(&c.name)))
            .collect();
        out.push_str(&format!(
            "<p><b>Native agy Commands</b><br/>{}</p>",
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
    crate::security::strip_child_env(&mut cmd);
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

#[allow(clippy::too_many_arguments)]
pub async fn collect_host_status(
    acp: &AcpClient,
    binding: &BindingRecord,
    model_label: &str,
    effort_label: Option<&str>,
    mode_label: &str,
    auto_delete_secs: u64,
    msg_count: usize,
    msg_limit: usize,
    ingress_summary: &str,
    lease_summary: &str,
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
    let disk_target = if Path::new(&binding.cwd).exists() {
        binding.cwd.as_str()
    } else if Path::new("/data").exists() {
        "/data"
    } else {
        "/"
    };
    let disk_line = run_host_command(
        Path::new("/"),
        "df",
        &["-h", disk_target],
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

    let eff_str = effort_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let del_str = if auto_delete_secs == 0 {
        "off".to_owned()
    } else {
        format!("{auto_delete_secs}s")
    };
    let cap_str = if msg_limit == 0 {
        format!("{msg_count}/∞")
    } else {
        format!("{msg_count}/{msg_limit}")
    };
    format!(
        "<h3>🖥 Host &amp; ACP Status</h3>        <table bordered striped>        <tr><th>Component</th><th>Value</th></tr>        <tr><td><b>ACP</b></td><td>{}</td></tr>        <tr><td><b>Session</b></td><td><code>{}</code></td></tr>        <tr><td><b>CWD</b></td><td><code>{}</code></td></tr>        <tr><td><b>Model</b></td><td><code>{}</code></td></tr>        <tr><td><b>Effort</b></td><td><code>{}</code></td></tr>        <tr><td><b>Mode / Policy</b></td><td><code>{}</code> · <code>{}</code></td></tr>        <tr><td><b>Cleanup</b></td><td>auto-delete=<code>{}</code> · msgs=<code>{}</code></td></tr>        <tr><td><b>Render</b></td><td>verbose=<code>{}</code> · table=<code>{}</code></td></tr>        <tr><td><b>Ingress</b></td><td><code>{}</code></td></tr>        <tr><td><b>Lease</b></td><td><code>{}</code></td></tr>        <tr><td><b>Load</b></td><td><code>{}</code></td></tr>        <tr><td><b>Memory</b></td><td><code>{}</code></td></tr>        <tr><td><b>Disk</b></td><td><code>{}</code></td></tr>        </table>",
        escape_html(&acp_str),
        escape_html(binding.session_id.as_deref().unwrap_or("none")),
        escape_html(&binding.cwd),
        escape_html(model_label),
        escape_html(eff_str),
        escape_html(mode_label),
        escape_html(binding.permission_policy.as_str()),
        escape_html(&del_str),
        escape_html(&cap_str),
        escape_html(binding.verbosity.as_str()),
        escape_html(binding.table_mode.as_str()),
        escape_html(ingress_summary),
        escape_html(lease_summary),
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

    let mut out = String::from("<h3>📈 agy Usage / Quota</h3>");
    for (group, rows) in groups {
        out.push_str(&format!(
            "<p><b>{}</b></p><table bordered striped><tr><th>Model</th><th>Remaining</th><th>Reset</th></tr>",
            escape_html(&group)
        ));
        for row in rows {
            let bar = render_usage_bar(row.pct);
            let pct_label = if (row.pct - row.pct.round()).abs() < 0.05 {
                format!("{:.0}%", row.pct.round())
            } else {
                format!("{:.1}%", row.pct)
            };
            let reset_cell = if row.reset.is_empty() {
                "-".to_owned()
            } else {
                format!("<code>{}</code>", escape_html(&row.reset))
            };
            out.push_str(&format!(
                "<tr><td><b>{}</b></td><td><code>[{bar}]</code> <b>{pct_label}</b></td><td>{reset_cell}</td></tr>",
                escape_html(&row.metric)
            ));
        }
        out.push_str("</table>");
    }
    out
}

fn render_usage_bar(pct: f64) -> String {
    let width = 10usize;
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
