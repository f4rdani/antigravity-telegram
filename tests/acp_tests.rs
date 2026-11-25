use agy_tg::acp::auth::{
    detect_verification_needed, extract_urls_from_text, extract_verification_links_from_log,
    extract_verification_links_with_fallback, parse_verification_links_from_log_text,
};
use agy_tg::acp::client::{AcpClient, AcpEvent};
use agy_tg::acp::protocol::{
    ContentBlock, InitializeResult, NewSessionResult, PermissionOutcome, SessionUpdate,
    SessionUpdateNotification,
};
use agy_tg::config::{AgyConfig, PermissionPolicy};
use agy_tg::error::AppError;
use agy_tg::security::SecretRedactor;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

#[test]
fn test_deserialize_captured_agent1_acp_payloads_and_future_fields() {
    let init_json = r#"{"protocolVersion":1,"agentCapabilities":{"loadSession":true,"load_session":true,"promptCapabilities":{"image":true,"audio":false,"embeddedContext":true},"sessionCapabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{}},"session_capabilities":{"resume":{},"close":{},"load":{},"list":{},"additionalDirectories":{}},"auth":{"logout":{}},"_meta":{"antigravity":{"tier":true,"systemPrompt":{"append":true}}},"extraFutureCap":{"enabled":true}},"agentInfo":{"name":"Antigravity ACP Server","version":"1.5.14"},"authMethods":[{"id":"oauth-personal","name":"Log in with Google","description":"Log in with your Google account"}],"futureTopField":42}"#;
    let init: InitializeResult = serde_json::from_str(init_json).unwrap();
    assert_eq!(init.agent_info.name, "Antigravity ACP Server");
    assert!(init.agent_capabilities.prompt_capabilities.image);
    assert!(init.agent_capabilities.prompt_capabilities.embedded_context);

    let new_sess_json = r#"{"sessionId":"8cc91fbf-7810-4bc7-916b-308e57441b90","models":{"availableModels":[{"modelId":"gemini-3.8-flash-high","name":"Gemini 3.8 Flash (High)"}],"currentModelId":"gemini-3.8-flash-high"},"modes":{"currentModeId":"auto","availableModes":[{"id":"auto","name":"Auto","description":"Auto mode"}]},"configOptions":[{"id":"model","name":"Model","category":"model","type":"select","currentValue":"gemini-3.8-flash","options":[{"value":"gemini-3.8-flash","name":"Gemini 3.8 Flash"}]},{"id":"thought_level","name":"Thinking Level","category":"thought_level","type":"select","currentValue":"high","options":[{"value":"high","name":"High"}]},{"id":"mode","name":"Mode","category":"mode","type":"select","currentValue":"auto","options":[{"value":"auto","name":"Auto"}]}]}"#;
    let ns: NewSessionResult = serde_json::from_str(new_sess_json).unwrap();
    assert_eq!(ns.session_id, "8cc91fbf-7810-4bc7-916b-308e57441b90");
    assert_eq!(ns.config_options.len(), 3);

    let upd_future = r#"{"sessionId":"s1","update":{"sessionUpdate":"future_agy_feature_v9","payload":{"foo":"bar"}}}"#;
    let parsed_future: SessionUpdateNotification = serde_json::from_str(upd_future).unwrap();
    assert!(matches!(
        parsed_future.update,
        Some(SessionUpdate::Unknown(_))
    ));

    let upd_cmd = r#"{"sessionId":"s1","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"goal","description":"Run goal"},{"name":"grill-me","description":"Interview"}]}}"#;
    let parsed_cmd: SessionUpdateNotification = serde_json::from_str(upd_cmd).unwrap();
    match parsed_cmd.update {
        Some(SessionUpdate::AvailableCommandsUpdate { commands }) => assert_eq!(commands.len(), 2),
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn test_verification_link_extraction_from_acp_log_and_offset() {
    let old_part = "\"validation_url\": \"https://accounts.google.com/v3/signin/continue?plt=STALE_OLD_LINK\"\n";
    let new_part = r#"
          "validation_url": "https://accounts.google.com/v3/signin/continue?plt=FRESH_TOKEN_1\u0026continue=https://developers.google.com/gemini-code-assist/auth/auth_success_gemini\u0026flowName=GlifWebSignIn",
          "validation_learn_more_url": "https://support.google.com/accounts?p=al_alert"
        }
      },
      {
        "@type": "type.googleapis.com/google.rpc.Help",
        "links": [
          {
            "description": "Verify your account",
            "url": "https://accounts.google.com/v3/signin/continue?plt=FRESH_TOKEN_1\u0026continue=https://developers.google.com/gemini-code-assist/auth/auth_success_gemini\u0026flowName=GlifWebSignIn"
          },
          {
            "description": "Learn more",
            "url": "https://support.google.com/accounts?p=al_alert"
          }
        ]
      }
E1123 02:37:01.882136 232 errorreport.go:282] generating and executing: PERMISSION_DENIED (code 403): Verify your account to continue.
"#;

    let dir = std::env::temp_dir().join(format!("agy_tg_log_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("acp.log");
    fs::write(&log_path, old_part).unwrap();
    let offset = fs::metadata(&log_path).unwrap().len();
    let mut full = old_part.to_owned();
    full.push_str(new_part);
    fs::write(&log_path, full).unwrap();

    let links = extract_verification_links_from_log(&log_path, offset);
    assert!(
        links
            .iter()
            .any(|l| l.url.contains("FRESH_TOKEN_1") && l.url.contains("&continue="))
    );
    assert!(
        links
            .iter()
            .any(|l| l.url == "https://support.google.com/accounts?p=al_alert")
    );
    assert!(!links.iter().any(|l| l.url.contains("STALE_OLD_LINK")));

    assert!(detect_verification_needed("\n⚠ Verification Required\n"));
    assert!(detect_verification_needed(
        "Eligibility check failed: Verify your account"
    ));
    let text_links = extract_urls_from_text(
        "Visit https://accounts.google.com/v3/signin/continue?plt=ABC\\u0026x=1.",
    );
    assert_eq!(text_links.len(), 1);
    assert_eq!(
        text_links[0].url,
        "https://accounts.google.com/v3/signin/continue?plt=ABC&x=1"
    );
    assert_eq!(parse_verification_links_from_log_text(new_part).len(), 2);

    let cached_only = format!(
        "{old_part}\n\"validation_url\": \"https://accounts.google.com/v3/signin/continue?plt=FIRST_LINK\"\n\"validation_url\": \"https://accounts.google.com/v3/signin/continue?plt=LATEST_CACHED\"\n\"validation_learn_more_url\": \"https://support.google.com/accounts?p=al_alert\"\n"
    );
    let prompt_tail = "E1123 03:38:04.135 errorreport.go:282] generating: PERMISSION_DENIED (code 403): Verify your account to continue.\n";
    fs::write(&log_path, &cached_only).unwrap();
    let proc_offset = old_part.len() as u64;
    let turn_offset = cached_only.len() as u64;
    fs::write(&log_path, format!("{cached_only}{prompt_tail}")).unwrap();

    assert!(extract_verification_links_from_log(&log_path, turn_offset).is_empty());
    let fallback_links =
        extract_verification_links_with_fallback(&log_path, turn_offset, proc_offset);
    assert!(fallback_links[0].url.contains("LATEST_CACHED"));
    assert!(
        !fallback_links
            .iter()
            .any(|l| l.url.contains("STALE_OLD_LINK"))
    );
    assert!(
        fallback_links
            .iter()
            .any(|l| l.url == "https://support.google.com/accounts?p=al_alert")
    );

    let truncated_links = extract_verification_links_with_fallback(&log_path, turn_offset, 99_999);
    assert!(truncated_links[0].url.contains("LATEST_CACHED"));

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_mock_acp_stdio_lifecycle_permissions_cancel_and_recovery() {
    let dir: PathBuf = std::env::temp_dir().join(format!("agy_tg_acp_mock_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let auth_flag = dir.join("authed");
    let script_path = dir.join("mock_agy");
    let log_path = dir.join("acp.log");

    let py_script = format!(
        r#"#!/usr/bin/env python3
import sys, json, os, time

AUTH_FLAG = {auth_flag:?}
active_cancel = False

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {{}}
    if method == "initialize":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentCapabilities":{{"loadSession":True,"promptCapabilities":{{"image":True,"embeddedContext":True}}}},"agentInfo":{{"name":"Mock ACP","version":"1.0"}},"authMethods":[{{"id":"oauth-personal","name":"Google","description":"OAuth"}}]}}}})
    elif method == "session/new":
        if not os.path.exists(AUTH_FLAG):
            send({{"jsonrpc":"2.0","id":mid,"error":{{"code":-32000,"message":"Authentication required"}}}})
        else:
            send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"sess-mock-1","models":{{"availableModels":[{{"modelId":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}}],"currentModelId":"gemini-4-neon-xhigh"}},"modes":{{"currentModeId":"auto","availableModes":[{{"id":"auto","name":"Auto","description":"Auto"}}]}},"configOptions":[{{"id":"model","name":"Model","category":"model","type":"select","currentValue":"gemini-4-neon-xhigh","options":[{{"value":"gemini-4-neon-xhigh","name":"Gemini 4 Neon"}}]}}]}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"sess-mock-1","update":{{"sessionUpdate":"available_commands_update","availableCommands":[{{"name":"compact","description":"Compact"}}]}}}}}})
    elif method == "session/resume":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":params.get("sessionId","sess-mock-1"),"configOptions":[]}}}})
    elif method == "session/set_config_option":
        send({{"jsonrpc":"2.0","id":mid,"result":{{"configOptions":[{{"id":params["configId"],"name":params["configId"],"category":params["configId"],"type":"select","currentValue":params["value"],"options":[{{"value":params["value"],"name":params["value"]}}]}}]}}}})
    elif method == "session/cancel":
        active_cancel = True
    elif method == "session/prompt":
        sid = params["sessionId"]
        txt = params["prompt"][0].get("text","")
        if "need_perm" in txt:
            send({{"jsonrpc":"2.0","id":9001,"method":"session/request_permission","params":{{"sessionId":sid,"toolCall":{{"toolCallId":"tc1","title":"Run rm","kind":"execute","status":"pending","rawInput":{{"cmd":"rm -rf tmp"}}}},"options":[{{"optionId":"allow_once","name":"Allow Once","kind":"allow_once"}},{{"optionId":"reject_once","name":"Deny","kind":"reject_once"}}]}}}})
            resp_line = sys.stdin.readline()
            resp = json.loads(resp_line)
            opt = resp["result"]["outcome"].get("optionId","none")
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":f"Permission={{opt}}"}}}}}}}})
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
        elif "slow_turn" in txt:
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"thinking..."}}}}}}}})
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}})
        else:
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_thought_chunk","content":{{"type":"text","text":"checking"}}}}}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"tool_call","toolCallId":"tc2","title":"Read Cargo.toml","kind":"read","status":"completed"}}}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"plan","entries":[{{"content":"Inspect","status":"completed","priority":"high"}}]}}}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"usage_update","used":500,"size":1000000}}}}}})
            send({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":sid,"update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Hello from mock"}}}}}}}})
            send({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}})
"#,
        auth_flag = auth_flag.to_string_lossy()
    );
    fs::write(&script_path, py_script).unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();

    let cfg = AgyConfig {
        binary: script_path,
        default_cwd: dir.clone(),
        acp_log_file: log_path,
        permission_policy: PermissionPolicy::Auto,
        ..Default::default()
    };
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let client = Arc::new(AcpClient::new(
        cfg,
        Arc::new(SecretRedactor::default()),
        ev_tx,
    ));

    let init = client.connect_and_initialize().await.unwrap();
    assert_eq!(init.agent_info.name, "Mock ACP");

    let unauth = client.new_session(&dir, &[], "", Vec::new()).await;
    assert!(matches!(unauth, Err(AppError::AuthRequired)));

    fs::write(&auth_flag, "1").unwrap();
    let sess = client.new_session(&dir, &[], "", Vec::new()).await.unwrap();
    assert_eq!(sess.session_id, "sess-mock-1");

    let opt_res = client
        .set_config_option(&sess.session_id, "model", "gemini-4-neon-xhigh")
        .await
        .unwrap();
    assert_eq!(
        opt_res.config_options[0].current_value,
        "gemini-4-neon-xhigh"
    );

    let p1 = client
        .prompt(
            &sess.session_id,
            vec![ContentBlock::Text {
                text: "hi".to_owned(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(p1.stop_reason, "end_turn");

    let mut saw_message = false;
    while let Ok(ev) = ev_rx.try_recv() {
        if let AcpEvent::SessionUpdate {
            update: SessionUpdate::AgentMessageChunk { text },
            ..
        } = ev
            && text.contains("Hello from mock")
        {
            saw_message = true;
        }
    }
    assert!(saw_message);

    let c_clone = Arc::clone(&client);
    let sid_clone = sess.session_id.clone();
    let perm_task = tokio::spawn(async move {
        c_clone
            .prompt(
                &sid_clone,
                vec![ContentBlock::Text {
                    text: "need_perm".to_owned(),
                }],
            )
            .await
    });
    let mut answered = false;
    while let Some(ev) = ev_rx.recv().await {
        if let AcpEvent::PermissionRequest { rpc_id, .. } = ev {
            client
                .respond_permission(
                    rpc_id,
                    PermissionOutcome::Selected {
                        option_id: "allow_once".to_owned(),
                    },
                )
                .await
                .unwrap();
            answered = true;
            break;
        }
    }
    assert!(answered);
    assert_eq!(perm_task.await.unwrap().unwrap().stop_reason, "end_turn");

    client.shutdown().await;
    assert!(!client.is_alive().await);
    let resumed = client
        .resume_session("sess-mock-1", &dir, Vec::new())
        .await
        .unwrap();
    assert_eq!(resumed.session_id, "sess-mock-1");

    client.shutdown().await;
    let _ = fs::remove_dir_all(&dir);
}
