use agy_tg::config::{AppConfig, PermissionPolicy, TableMode, TelegramConfig, Verbosity};
use agy_tg::security::{
    AccessGuard, CHILD_ENV_DENYLIST, SecretRedactor, constant_time_eq, safe_join_under,
    sanitize_filename, strip_child_env,
};
use agy_tg::storage::Storage;
use std::fs;
use std::path::PathBuf;

#[test]
fn test_fail_closed_allowlist_and_access_guard() {
    let empty_cfg = TelegramConfig::default();
    assert!(AccessGuard::from_config(&empty_cfg).is_err());

    let mut app_cfg = AppConfig::default();
    assert!(app_cfg.validate_allowlist().is_err());
    app_cfg.telegram.allowed_user_ids = vec![1001];
    app_cfg.telegram.allowed_chat_ids = vec![-100200300];
    let guard = AccessGuard::from_config(&app_cfg.telegram).unwrap();
    assert!(guard.is_authorized(1001, -100200300));
    assert!(!guard.is_authorized(9999, -100200300));
    assert!(!guard.is_authorized(1001, 5555));
}

#[test]
fn test_secret_redactor_scrubs_secrets_but_keeps_verification_links() {
    let redactor = SecretRedactor::new(vec!["123456:ABCdefGHIjklMNOpqrSTUvwxYZ".to_owned()]);
    let sample = "url=https://api.telegram.org/bot12345678:ABCDEFGHIJKLMNOPQRSTUV/getUpdates \
        ibk=ibk_imyfqja7esqqn3hn7j6qs62vm3ncaoxzxk5a2qyvwtv4n6mp5wtq \
        gkey=AIzaSyDummyKeyValueForTestingPurposes12345 \
        bearer=Bearer superSecretBearerTokenValue12345 \
        verify=https://accounts.google.com/v3/signin/continue?plt=AKgnsbvf123&flowName=GlifWebSignIn";

    let clean = redactor.redact(sample);
    assert!(!clean.contains("ABCDEFGHIJKLMNOPQRSTUV"));
    assert!(!clean.contains("ibk_imyfqja7esqqn3hn7j6qs62vm3ncaoxzxk5a2qyvwtv4n6mp5wtq"));
    assert!(!clean.contains("AIzaSyDummyKeyValueForTestingPurposes12345"));
    assert!(!clean.contains("superSecretBearerTokenValue12345"));
    assert!(clean.contains(
        "https://accounts.google.com/v3/signin/continue?plt=AKgnsbvf123&flowName=GlifWebSignIn"
    ));
}

#[test]
fn test_path_sanitization_and_traversal_blocking() {
    assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_filename(".."), "upload.bin");
    assert_eq!(sanitize_filename("..."), "upload.bin");
    assert_eq!(sanitize_filename("hello world!.rs"), "hello_world_.rs");

    let base = std::env::temp_dir().join(format!("agy_tg_sec_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).unwrap();

    assert!(safe_join_under(&base, "../escape.txt").is_err());
    assert!(safe_join_under(&base, "/etc/passwd").is_err());
    assert!(safe_join_under(&base, "bad\0name.txt").is_err());

    let ok_path = safe_join_under(&base, "sub/file.txt").unwrap();
    assert!(ok_path.starts_with(fs::canonicalize(&base).unwrap()));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn test_sqlite_wal_persistence_across_reopen() {
    let dir: PathBuf = std::env::temp_dir().join(format!("agy_tg_db_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");

    {
        let storage = Storage::open(&db_path).unwrap();
        let mut binding = storage
            .get_or_init_binding(
                42,
                10,
                "/data/workspace",
                &[],
                Verbosity::Medium,
                TableMode::Auto,
                PermissionPolicy::Auto,
            )
            .unwrap();
        binding.session_id = Some("sess-abc".to_owned());
        binding.verbosity = Verbosity::High;
        binding.table_mode = TableMode::Cards;
        binding.last_prompt_json = Some("[{\"type\":\"text\",\"text\":\"hi\"}]".to_owned());
        storage.save_binding(&binding).unwrap();
        storage.set_last_update_id(777).unwrap();
        storage
            .record_message(
                42,
                10,
                501,
                "user",
                "initial text",
                "",
                &["a.png".to_owned()],
            )
            .unwrap();
        storage
            .record_audit(999, 42, "unauthorized_message", "dropped")
            .unwrap();
    }

    let reopened = Storage::open(&db_path).unwrap();
    assert_eq!(reopened.get_last_update_id().unwrap(), Some(777));
    let b = reopened
        .get_or_init_binding(
            42,
            10,
            "/data/workspace",
            &[],
            Verbosity::Low,
            TableMode::Box,
            PermissionPolicy::Interactive,
        )
        .unwrap();
    assert_eq!(b.session_id.as_deref(), Some("sess-abc"));
    assert_eq!(b.verbosity, Verbosity::High);
    assert_eq!(b.table_mode, TableMode::Cards);
    assert!(b.last_prompt_json.is_some());

    let msg = reopened.get_message(42, 501).unwrap().unwrap();
    assert_eq!(msg.text_content, "initial text");
    assert_eq!(msg.file_paths, vec!["a.png".to_owned()]);

    let audit = reopened.recent_audit(5).unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].event_type, "unauthorized_message");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_resolve_agent_send_path_allows_workspace_and_blocks_secrets() {
    use agy_tg::security::resolve_agent_send_path;

    let base = std::env::temp_dir().join(format!("agy_tg_agent_sec_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".ssh")).unwrap();
    fs::create_dir_all(base.join("out")).unwrap();

    let ok_file = base.join("out/report.png");
    let env_file = base.join(".env");
    let env_prod = base.join(".env.production");
    let ssh_key = base.join(".ssh/id_ed25519");
    let db_file = base.join("state.db");
    fs::write(&ok_file, b"png").unwrap();
    fs::write(&env_file, b"SECRET=1").unwrap();
    fs::write(&env_prod, b"SECRET=2").unwrap();
    fs::write(&ssh_key, b"KEY").unwrap();
    fs::write(&db_file, b"SQLITE").unwrap();

    let blocked = vec![db_file.clone()];
    let resolved = resolve_agent_send_path(&base, "out/report.png", &blocked).unwrap();
    assert_eq!(resolved, fs::canonicalize(&ok_file).unwrap());

    assert!(resolve_agent_send_path(&base, ".env", &blocked).is_err());
    assert!(resolve_agent_send_path(&base, ".env.production", &blocked).is_err());
    assert!(resolve_agent_send_path(&base, ".ssh/id_ed25519", &blocked).is_err());
    assert!(resolve_agent_send_path(&base, "state.db", &blocked).is_err());
    assert!(resolve_agent_send_path(&base, "/proc/version", &blocked).is_err());

    let _ = fs::remove_dir_all(&base);
}

#[tokio::test]
async fn test_child_env_isolation_strips_sensitive_vars() {
    let mut cmd = tokio::process::Command::new("/bin/sh");
    for (idx, key) in CHILD_ENV_DENYLIST.iter().enumerate() {
        cmd.env(key, format!("dummy_secret_val_{idx}"));
    }
    strip_child_env(&mut cmd);
    cmd.env("SAFE_VAR_TEST", "visible_123");
    cmd.args(["-c", "env"]);
    let out = cmd.output().await.unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("SAFE_VAR_TEST=visible_123"));
    for key in CHILD_ENV_DENYLIST {
        assert!(
            !stdout.contains(&format!("{key}=")),
            "child inherited secret env var {key}"
        );
    }
}

#[test]
fn test_constant_time_eq_and_ibp_redaction() {
    assert!(constant_time_eq(b"secret_value_123", b"secret_value_123"));
    assert!(!constant_time_eq(b"secret_value_123", b"secret_value_124"));
    assert!(!constant_time_eq(b"short", b"longer"));
    assert!(constant_time_eq(b"", b""));

    let mut redactor = SecretRedactor::new(vec!["webhook_path_secret_abcdefgh12345678".to_owned()]);
    redactor.add_secret("webhook_header_secret_zyxwvut98765432".to_owned());
    let sample = "url=https://8787-abc.instabox.tech/tg/webhook_path_secret_abcdefgh12345678?_token=ibp_abcdefghijklmnopqrstuvwxyz123456 hdr=webhook_header_secret_zyxwvut98765432 key=ibk_1234567890abcdef123456";
    let clean = redactor.redact(sample);
    assert!(!clean.contains("webhook_path_secret_abcdefgh12345678"));
    assert!(!clean.contains("webhook_header_secret_zyxwvut98765432"));
    assert!(!clean.contains("ibp_abcdefghijklmnopqrstuvwxyz123456"));
    assert!(!clean.contains("ibk_1234567890abcdef123456"));
    assert!(clean.contains("[REDACTED_IBP]"));
    assert!(clean.contains("[REDACTED_IBK]"));
}
