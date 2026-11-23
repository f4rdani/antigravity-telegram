use agy_tg::acp::client::AcpClient;
use agy_tg::app::BotEngine;
use agy_tg::config::{AppConfig, TableMode};
use agy_tg::error::AppError;
use agy_tg::markdown::{RenderOptions, render_markdown_to_telegram};
use agy_tg::security::{AccessGuard, SecretRedactor};
use agy_tg::storage::Storage;
use agy_tg::telegram::api::{ReqwestTelegramApi, TelegramApi};
use clap::{Parser, Subcommand};
use secrecy::ExposeSecret;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "agy-tg",
    version,
    about = "1:1 Telegram remote bridge for agy CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Run {
        #[arg(long, default_value = "/data/config/agy-tg/config.toml")]
        config: PathBuf,
    },
    Check {
        #[arg(long, default_value = "/data/config/agy-tg/config.toml")]
        config: PathBuf,
    },
    RenderTest {
        file: PathBuf,
        #[arg(long, default_value = "auto")]
        table_mode: String,
        #[arg(long)]
        png_out: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let cli = Cli::parse();
    match cli.command {
        Commands::Run { config } => run_daemon(config).await?,
        Commands::Check { config } => run_check(config).await?,
        Commands::RenderTest {
            file,
            table_mode,
            png_out,
        } => run_render_test(file, table_mode, png_out)?,
    }
    Ok(())
}

async fn run_daemon(config_path: PathBuf) -> Result<(), AppError> {
    let cfg = AppConfig::load(Some(&config_path))?;
    cfg.validate_for_run()?;
    let guard = AccessGuard::from_config(&cfg.telegram)?;
    let token = cfg.require_bot_token()?.clone();
    let redactor = Arc::new(SecretRedactor::new(vec![token.expose_secret().to_owned()]));
    let storage = Storage::open(&cfg.storage.db_path)?;

    let tg = Arc::new(ReqwestTelegramApi::new(
        cfg.telegram.api_base_url.clone(),
        token,
        Arc::clone(&redactor),
    )?);
    let me = tg.get_me().await?;
    tracing::info!(bot_id = me.id, username = ?me.username, "telegram bot authenticated");

    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    acp.connect_and_initialize().await?;

    let engine = BotEngine::new(cfg, tg, acp, storage, guard, redactor);
    let _ev_handle = engine.start_event_loop(ev_rx);
    engine.run_polling().await
}

async fn run_check(config_path: PathBuf) -> Result<(), AppError> {
    let cfg = AppConfig::load(Some(&config_path))?;
    cfg.validate_allowlist()?;
    println!(
        "[OK] allowlist configured ({} user ids)",
        cfg.telegram.allowed_user_ids.len()
    );

    let storage = Storage::open(&cfg.storage.db_path)?;
    let _ = storage.get_last_update_id()?;
    println!(
        "[OK] sqlite WAL opened at {}",
        cfg.storage.db_path.display()
    );

    let redactor = Arc::new(SecretRedactor::default());
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    let init = acp.connect_and_initialize().await?;
    println!(
        "[OK] agy acp initialized: {} v{} (image={}, context={})",
        init.agent_info.name,
        init.agent_info.version,
        init.agent_capabilities.prompt_capabilities.image,
        init.agent_capabilities.prompt_capabilities.embedded_context
    );
    acp.shutdown().await;

    match cfg.require_bot_token() {
        Ok(token) => {
            let tg_redactor = Arc::new(SecretRedactor::new(vec![token.expose_secret().to_owned()]));
            let tg = ReqwestTelegramApi::new(
                cfg.telegram.api_base_url.clone(),
                token.clone(),
                tg_redactor,
            )?;
            let me = tg.get_me().await?;
            println!(
                "[OK] telegram bot verified: @{} (id={})",
                me.username.as_deref().unwrap_or("unknown"),
                me.id
            );
        }
        Err(e) => {
            println!("[WARN] telegram check skipped: {e}");
        }
    }

    #[cfg(feature = "table-image")]
    {
        let sample = agy_tg::markdown::CapturedTable::new(
            vec!["Check".to_owned(), "Status".to_owned()],
            vec!["Check".to_owned(), "Status".to_owned()],
            vec![
                agy_tg::markdown::TableAlignment::Left,
                agy_tg::markdown::TableAlignment::Right,
            ],
            vec![vec!["Font DB".to_owned(), "OK".to_owned()]],
            vec![vec!["Font DB".to_owned(), "OK".to_owned()]],
        );
        let png = agy_tg::markdown::table_image::render_table_png(&sample)?;
        println!(
            "[OK] table-image PNG renderer functional ({} bytes)",
            png.len()
        );
    }

    Ok(())
}

fn run_render_test(
    file: PathBuf,
    table_mode: String,
    png_out: Option<PathBuf>,
) -> Result<(), AppError> {
    let md = std::fs::read_to_string(&file)?;
    let mode = TableMode::from_str(&table_mode)?;
    let rendered = render_markdown_to_telegram(
        &md,
        &RenderOptions {
            table_mode: mode,
            max_box_width: 48,
            max_utf16: 3950,
        },
    );
    for (idx, chunk) in rendered.html_chunks.iter().enumerate() {
        println!(
            "=== CHUNK {} ({} utf16 units) ===",
            idx + 1,
            chunk.encode_utf16().count()
        );
        println!("{chunk}");
    }
    #[cfg(feature = "table-image")]
    if let Some(dir) = png_out {
        std::fs::create_dir_all(&dir)?;
        for (idx, tbl) in rendered.tables.iter().enumerate() {
            let png = agy_tg::markdown::table_image::render_table_png(tbl)?;
            let out_path = dir.join(format!("table_{}_{}.png", idx + 1, tbl.id));
            std::fs::write(&out_path, &png)?;
            println!("[PNG] {} ({} bytes)", out_path.display(), png.len());
        }
    }
    #[cfg(not(feature = "table-image"))]
    let _ = png_out;
    Ok(())
}
