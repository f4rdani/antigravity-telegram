use agy_tg::acp::client::AcpClient;
use agy_tg::app::BotEngine;
use agy_tg::app::router::shutdown_signal;
use agy_tg::app::state::LeaseStatusSnapshot;
use agy_tg::config::{AppConfig, TableMode};
use agy_tg::error::AppError;
use agy_tg::instabox::activity::spawn_lease_keeper;
use agy_tg::instabox::api::{HttpInstaboxApi, InstaboxApi, resolve_machine_id};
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
    WebhookInfo {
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
    McpBridge,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if matches!(cli.command, Commands::McpBridge) {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(filter)
            .init();
        agy_tg::mcp_bridge::run_mcp_bridge().await?;
        return Ok(());
    }
    tracing_subscriber::fmt().with_env_filter(filter).init();

    match cli.command {
        Commands::Run { config } => run_daemon(config).await?,
        Commands::Check { config } => run_check(config).await?,
        Commands::WebhookInfo { config } => run_webhook_info(config).await?,
        Commands::RenderTest {
            file,
            table_mode,
            png_out,
        } => run_render_test(file, table_mode, png_out)?,
        Commands::McpBridge => unreachable!(),
    }
    Ok(())
}

async fn run_daemon(config_path: PathBuf) -> Result<(), AppError> {
    let cfg = AppConfig::load(Some(&config_path))?;
    cfg.validate_for_run()?;
    let guard = AccessGuard::from_config(&cfg.telegram)?;
    let token = cfg.require_bot_token()?.clone();
    let redactor = Arc::new(SecretRedactor::new(cfg.secret_literals()));
    let storage = Storage::open(&cfg.storage.db_path)?;

    let tg = Arc::new(ReqwestTelegramApi::new(
        cfg.telegram.api_base_url.clone(),
        token,
        Arc::clone(&redactor),
    )?);
    let me = tg.get_me().await?;
    tracing::info!(
        bot_id = me.id,
        username = ?me.username,
        has_topics_enabled = me.has_topics_enabled,
        has_topic_sidebar = me.has_topic_sidebar,
        "telegram bot authenticated"
    );

    if let Err(e) = tg
        .set_my_settings(agy_tg::telegram::types::SetMySettingsParams {
            has_topics_enabled: Some(cfg.telegram.enable_private_topics),
            allows_users_to_create_topics: Some(cfg.telegram.allow_user_create_topics),
            has_topic_sidebar: Some(cfg.telegram.enable_topic_sidebar),
        })
        .await
    {
        tracing::warn!(error = %e, "setMySettings call failed; continuing");
    } else {
        tracing::info!(
            enable_private_topics = cfg.telegram.enable_private_topics,
            allow_user_create_topics = cfg.telegram.allow_user_create_topics,
            enable_topic_sidebar = cfg.telegram.enable_topic_sidebar,
            "telegram private topic settings updated"
        );
    }

    let socket_path = cfg
        .storage
        .db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("/tmp"))
        .join("ipc.sock");
    let ipc_token = agy_tg::ipc::generate_random_token_hex();
    let binary_path =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/data/home/.local/bin/agy-tg"));

    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let acp = Arc::new(AcpClient::new(
        cfg.agy.clone(),
        Arc::clone(&redactor),
        ev_tx,
    ));
    acp.connect_and_initialize().await?;

    let engine = BotEngine::new(cfg, tg, acp, storage, guard, redactor);
    if let Some(cfg_dir) = config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        engine.state.set_config_dir(cfg_dir.to_path_buf()).await;
    }
    engine.state.set_bot_username(me.username.clone()).await;
    let _ipc_handle = agy_tg::ipc::start_ipc_server(
        Arc::clone(&engine.state),
        socket_path.clone(),
        ipc_token.clone(),
    )?;
    engine
        .state
        .set_ipc_bridge(agy_tg::ipc::IpcBridgeConfig {
            socket_path,
            token: ipc_token,
            binary_path,
        })
        .await;
    let _ev_handle = engine.start_event_loop(ev_rx);
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let instabox_cfg = engine.state.config.instabox.clone();
    let lease_handle = if instabox_cfg.activity_lease_enabled {
        let machine_id = resolve_machine_id(&instabox_cfg.machine_id);
        let api_key = instabox_cfg
            .api_key
            .as_ref()
            .map(|s| s.expose_secret().to_owned());
        match (machine_id, api_key) {
            (Some(mid), Some(key)) => {
                match HttpInstaboxApi::new(
                    instabox_cfg.api_base_url.clone(),
                    mid,
                    key,
                    Arc::clone(&engine.state.redactor),
                ) {
                    Ok(client) => {
                        let api: Arc<dyn InstaboxApi> = Arc::new(client);
                        Some(spawn_lease_keeper(
                            Arc::clone(&engine.state),
                            api,
                            shutdown_rx,
                        ))
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed creating Instabox API client; lease keeper disabled");
                        *engine.state.lease_status.lock().await = LeaseStatusSnapshot {
                            enabled: false,
                            phase: "disabled".to_owned(),
                            last_error: Some("client init error".to_owned()),
                            ..Default::default()
                        };
                        None
                    }
                }
            }
            (None, _) => {
                tracing::warn!("instabox machine ID not found; activity lease disabled");
                *engine.state.lease_status.lock().await = LeaseStatusSnapshot {
                    enabled: false,
                    phase: "disabled".to_owned(),
                    last_error: Some("no machine ID".to_owned()),
                    ..Default::default()
                };
                None
            }
            (_, None) => {
                tracing::warn!("INSTABOX_API_KEY not set; activity lease disabled");
                *engine.state.lease_status.lock().await = LeaseStatusSnapshot {
                    enabled: false,
                    phase: "disabled".to_owned(),
                    last_error: Some("INSTABOX_API_KEY not set".to_owned()),
                    ..Default::default()
                };
                None
            }
        }
    } else {
        *engine.state.lease_status.lock().await = LeaseStatusSnapshot {
            enabled: false,
            phase: "disabled".to_owned(),
            ..Default::default()
        };
        None
    };

    let run_res = engine
        .run_with_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await;

    if let Some(h) = lease_handle {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(6), h).await;
    }
    run_res
}

async fn run_webhook_info(config_path: PathBuf) -> Result<(), AppError> {
    let cfg = AppConfig::load(Some(&config_path))?;
    let token = cfg.require_bot_token()?.clone();
    let redactor = Arc::new(SecretRedactor::new(cfg.secret_literals()));
    let tg = ReqwestTelegramApi::new(
        cfg.telegram.api_base_url.clone(),
        token,
        Arc::clone(&redactor),
    )?;
    let info = tg.get_webhook_info().await?;
    let safe_url = if info.url.is_empty() {
        "<unset>".to_owned()
    } else {
        redactor.redact(&info.url)
    };
    let safe_err = info
        .last_error_message
        .as_deref()
        .map(|s| redactor.redact(s))
        .unwrap_or_else(|| "none".to_owned());
    println!("ingress_config={}", cfg.telegram.ingress);
    println!("url={safe_url}");
    println!("has_custom_certificate={}", info.has_custom_certificate);
    println!("pending_update_count={}", info.pending_update_count);
    println!("max_connections={:?}", info.max_connections);
    println!("last_error_date={:?}", info.last_error_date);
    println!("last_error_message={safe_err}");
    Ok(())
}

async fn run_check(config_path: PathBuf) -> Result<(), AppError> {
    let cfg = AppConfig::load(Some(&config_path))?;
    cfg.validate_allowlist()?;
    println!(
        "[OK] allowlist configured ({} user ids)",
        cfg.telegram.allowed_user_ids.len()
    );

    if !cfg.agy.default_cwd.is_dir() {
        return Err(AppError::Config(format!(
            "agy.default_cwd does not exist or is not a directory: {}",
            cfg.agy.default_cwd.display()
        )));
    }
    println!(
        "[OK] default_cwd verified: {}",
        cfg.agy.default_cwd.display()
    );

    cfg.validate_webhook()?;
    if cfg.telegram.ingress == agy_tg::config::IngressMode::Webhook {
        println!("[OK] webhook config validated");
    }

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
            let tg_redactor = Arc::new(SecretRedactor::new(cfg.secret_literals()));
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
    let opts = RenderOptions {
        table_mode: mode,
        max_box_width: 48,
        max_utf16: 3950,
    };
    let rendered = if mode.uses_rich_tables() {
        agy_tg::markdown::rich::render_rich_markdown_to_chunks(&md, &opts)
    } else {
        render_markdown_to_telegram(&md, &opts)
    };
    for (idx, chunk) in rendered.html_chunks.iter().enumerate() {
        println!(
            "=== CHUNK {} ({} chars / {} utf16) ===",
            idx + 1,
            chunk.chars().count(),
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
