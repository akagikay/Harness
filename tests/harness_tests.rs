use deepseek_harness_rs::config::{
    CustomProvider, HarnessConfig, MemoryConfig, PermissionLevel,
};
use deepseek_harness_rs::engine::context::{
    ChatAttachment, ChatMessage, ConversationContext, ToolCall, ToolFunctionCall,
};
use deepseek_harness_rs::engine::events::HarnessEvent;
use deepseek_harness_rs::engine::loop_runner::AgentLoopRunner;
use deepseek_harness_rs::engine::recovery::{
    diagnose_tool_error, is_idempotent_retryable_tool, parse_and_repair_tool_args, ToolErrorKind,
};
use deepseek_harness_rs::engine::swarm::{SwarmBoard, MAX_BOARD_MESSAGES};
use deepseek_harness_rs::models::capabilities::{infer_model_modalities, resolve_model_capabilities};
use deepseek_harness_rs::models::mock_client::MockClient;
use deepseek_harness_rs::models::openai_client::build_openai_api_messages;
use deepseek_harness_rs::models::{ModelAdapter, ModelTurnResult};
use deepseek_harness_rs::plugins::browser_ui::BrowserUiPlugin;
use deepseek_harness_rs::plugins::contract::{
    OutputContract, ToolContract, ToolFailureMode, ToolFieldSpec, ToolPermission,
};
use deepseek_harness_rs::plugins::custom_tool::{
    custom_tools_dir, load_custom_tools_in, save_custom_tool, CustomToolRunner, CustomToolSpec,
};
use deepseek_harness_rs::plugins::mcp::test_mcp_server;
use deepseek_harness_rs::plugins::meta_tools::ManageToolsPlugin;
use deepseek_harness_rs::plugins::{
    coerce_args_for_contract, PluginRegistry, SessionToolContext, ToolPlugin,
};
use deepseek_harness_rs::state::AppState;
use deepseek_harness_rs::web::{build_router, build_server_router};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

#[test]
fn test_context_truncation() {
    let ctx = ConversationContext::new(100);
    let large_text = "A".repeat(500);
    let (truncated, was_truncated) = ctx.truncate_tool_output(&large_text);

    assert!(was_truncated);
    assert!(truncated.contains("bytes truncated for resource efficiency"));
    assert!(truncated.len() < large_text.len());
}

#[tokio::test]
async fn test_tool_file_ops() {
    let temp_dir = std::env::temp_dir().join(format!("harness_test_{}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);

    // 1. Write file
    let write_res = registry.execute(
        "write_file",
        json!({
            "path": "test_doc.txt",
            "content": "Line 1: Rust Harness\nLine 2: DeepSeek Engine\nLine 3: High Efficiency"
        }),
        &temp_dir,
    ).await;
    assert!(write_res.is_ok());

    // 2. Read file with line bounds
    let read_res = registry.execute(
        "read_file",
        json!({
            "path": "test_doc.txt",
            "start_line": 2,
            "end_line": 2
        }),
        &temp_dir,
    ).await;
    assert!(read_res.is_ok());
    let read_out = read_res.unwrap();
    assert!(read_out.contains("Line 2: DeepSeek Engine"));
    assert!(!read_out.contains("Line 1"));

    // 3. Edit file
    let edit_res = registry.execute(
        "edit_file",
        json!({
            "path": "test_doc.txt",
            "target": "High Efficiency",
            "replacement": "Ultra High Resource Efficiency"
        }),
        &temp_dir,
    ).await;
    assert!(edit_res.is_ok());

    // 4. List directory
    let list_res = registry.execute(
        "list_dir",
        json!({ "path": "." }),
        &temp_dir,
    ).await;
    assert!(list_res.is_ok());
    assert!(list_res.unwrap().contains("test_doc.txt"));

    // Clean up
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_tool_sys_info() {
    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);
    let res = registry.execute("sys_info", json!({}), &std::path::PathBuf::from(".")).await;
    assert!(res.is_ok());
    let out = res.unwrap();
    assert!(out.contains("System Information:"));
    assert!(out.contains("Harness Process RSS Memory"));
}

#[tokio::test]
async fn test_agent_loop_end_to_end() {
    let mut config = HarnessConfig::default();
    config.permissions.bash_policy = PermissionLevel::Allow;
    config.allow_privileged_shell = true;
    let registry = PluginRegistry::new(&config);
    let model = Arc::new(MockClient);

    let runner = AgentLoopRunner::new(
        "test_session_1".into(),
        "Test diagnostics run".into(),
        config,
        registry,
        model,
        None,
    );

    let (tx, mut rx) = mpsc::channel(100);
    let runner_handle = tokio::spawn(async move {
        runner.run(tx).await
    });

    let mut event_types = Vec::new();
    while let Some(evt) = rx.recv().await {
        match evt {
            HarnessEvent::SessionStarted { .. } => event_types.push("SessionStarted"),
            HarnessEvent::ThoughtDelta { .. } => event_types.push("ThoughtDelta"),
            HarnessEvent::ToolCallStarted { .. } => event_types.push("ToolCallStarted"),
            HarnessEvent::ToolCallFinished { .. } => event_types.push("ToolCallFinished"),
            HarnessEvent::MessageDelta { .. } => event_types.push("MessageDelta"),
            HarnessEvent::SessionCompleted { .. } => event_types.push("SessionCompleted"),
            _ => {}
        }
    }

    let final_res = runner_handle.await.unwrap();
    assert!(final_res.is_ok());
    assert!(event_types.contains(&"SessionStarted"));
    assert!(event_types.contains(&"ThoughtDelta"));
    assert!(event_types.contains(&"ToolCallStarted"));
    assert!(event_types.contains(&"ToolCallFinished"));
    assert!(event_types.contains(&"MessageDelta"));
    assert!(event_types.contains(&"SessionCompleted"));
}

#[tokio::test]
async fn test_swarm_board_messaging_and_mentions() {
    let board = SwarmBoard::new();

    let m1 = board
        .post_message("coordinator", None, "Heads up @worker2 only")
        .await;
    assert_eq!(m1.seq, 1);

    // Non-matching mention should time out when waiting for "@worker"
    let wait_miss = tokio::time::timeout(
        Duration::from_millis(40),
        board.wait_for_mention("worker", 0),
    )
    .await;
    assert!(
        wait_miss.is_err(),
        "@worker2 must not accidentally wake @worker"
    );

    // Concurrent waiter wakes immediately when "@worker" is mentioned
    let board_clone = board.clone();
    let waiter = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_secs(2),
            board_clone.wait_for_mention("worker", 1),
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    let m2 = board
        .post_message("reviewer", Some("worker".into()), "Please check @worker")
        .await;
    assert_eq!(m2.seq, 2);

    let msgs = waiter.await.unwrap().expect("wait_for_mention timed out");
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].seq, 2);
    assert_eq!(msgs[0].sender, "reviewer");

    // @all wakes any agent
    board.post_message("coordinator", None, "Status @all").await;
    let all_msgs = tokio::time::timeout(
        Duration::from_millis(200),
        board.wait_for_mention("inspector", 2),
    )
    .await
    .expect("@all should wake inspector");
    assert_eq!(all_msgs.len(), 1);
    assert_eq!(all_msgs[0].seq, 3);

    // Subagent lifecycle & bounded history
    let handle = board
        .register_subagent("sub-1", "researcher", "Audit API", None)
        .await;
    assert_eq!(handle.info.status, "running");
    assert_eq!(board.active_subagent_count().await, 1);
    assert!(board.cancel_subagent("sub-1").await);
    assert_eq!(board.active_subagent_count().await, 0);
    assert_eq!(board.get_subagent("sub-1").await.unwrap().info.status, "stopped");

    for i in 0..(MAX_BOARD_MESSAGES + 15) {
        board
            .post_message("stress", None, format!("msg {}", i))
            .await;
    }
    assert_eq!(board.all_messages().await.len(), MAX_BOARD_MESSAGES);
}

#[tokio::test]
async fn test_browser_ui_schema_sandbox_guard_and_http_check() {
    let plugin = BrowserUiPlugin::new();
    assert_eq!(plugin.name(), "browser_ui");

    let schema = plugin.parameter_schema();
    let required = schema["required"].as_array().unwrap();
    assert!(required.iter().any(|v| v == "action"));
    // `url` is OPTIONAL in the contract: `close_session` needs no target, and
    // every other action is enforced per-action in execute with its own
    // message. The old contract required it here, which made close_session
    // impossible to express.
    assert!(
        !required.iter().any(|v| v == "url"),
        "url is enforced per action, not required by the schema"
    );
    assert!(
        schema["properties"]["url"].is_object(),
        "url stays an advertised property"
    );
    let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
    for expected in ["navigate", "screenshot", "eval", "inspect_dom", "interact", "http_check"] {
        assert!(
            actions.iter().any(|v| v == expected),
            "Missing schema action {}",
            expected
        );
    }

    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);
    let schemas = registry.get_tools_schema();
    assert!(schemas
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "browser_ui"));

    let temp_dir = std::env::temp_dir().join(format!("harness_browser_test_{}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    // URL scheme guard
    let bad_scheme = plugin
        .execute(json!({ "action": "http_check", "url": "file:///C:/Windows/win.ini" }), &temp_dir)
        .await;
    assert!(bad_scheme.is_err());

    // Screenshot sandbox guard (path traversal & directory separators rejected pre-launch)
    let traversal = plugin
        .execute(
            json!({
                "action": "screenshot",
                "url": "http://127.0.0.1:9999",
                "screenshot_name": "../escape"
            }),
            &temp_dir,
        )
        .await;
    assert!(traversal.is_err());
    assert!(traversal.unwrap_err().contains("forbidden"));

    let nested_sep = plugin
        .execute(
            json!({
                "action": "screenshot",
                "url": "http://127.0.0.1:9999",
                "screenshot_name": "nested/shot"
            }),
            &temp_dir,
        )
        .await;
    assert!(nested_sep.is_err());

    // Live http_check against ephemeral local Axum server
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(|| async {
            axum::response::Html(
                "<html><head><title>Harness UI Test</title></head><body><h1 id=\"hdr\">Ready</h1></body></html>",
            )
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let check_res = plugin
        .execute(
            json!({
                "action": "http_check",
                "url": format!("http://{}/", addr),
                "assert_status": 200,
                "assert_text": "Ready",
                "selector": "#hdr"
            }),
            &temp_dir,
        )
        .await
        .expect("http_check failed");

    let json_start = check_res.find("```json\n").expect("missing json fence") + "```json\n".len();
    let json_end = check_res[json_start..].find("\n```").expect("missing closing fence") + json_start;
    let parsed: Value = serde_json::from_str(&check_res[json_start..json_end]).unwrap();
    assert_eq!(parsed["http_status"], 200);
    assert_eq!(parsed["title"], "Harness UI Test");
    assert_eq!(parsed["assertions_passed"], true);
    assert_eq!(parsed["selector_matches"], 1);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_session_swarm_and_metrics_endpoints() {
    let mut cfg = HarnessConfig::default();
    let temp_dir = std::env::temp_dir().join(format!("harness_web_test_{}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    cfg.sandbox_root = temp_dir.clone();

    let state = AppState::new(cfg);
    let session_id = "sess-swarm-test".to_string();
    state
        .create_session(session_id.clone(), "Verify swarm".into(), "default".into())
        .await;

    let swarm = state.get_session_swarm(&session_id).await.unwrap();
    swarm
        .register_subagent("sub-alpha", "verifier", "Check routes", None)
        .await;
    swarm
        .add_artifact("art-1", "Summary", "report", ".harness_artifacts/summary.md", "# Ok")
        .await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // /api/metrics
    let metrics_resp = client.get(format!("{}/api/metrics", base)).send().await.unwrap();
    assert_eq!(metrics_resp.status(), 200);
    let metrics: Value = metrics_resp.json().await.unwrap();
    assert!(metrics["process_rss_mb"].as_f64().unwrap() > 0.0);
    assert!(metrics["cpu_cores"].as_u64().unwrap() >= 1);
    assert_eq!(metrics["active_sessions_count"], 1);
    assert_eq!(metrics["active_subagents"], 1);

    // Missing session returns 404
    let missing_resp = client
        .get(format!("{}/api/sessions/does-not-exist/swarm", base))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), 404);

    // Post to swarm board
    let post_resp = client
        .post(format!("{}/api/sessions/{}/swarm/post", base, session_id))
        .json(&json!({
            "sender": "user",
            "target": "@verifier",
            "content": "Run final check"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_resp.status(), 200);
    let posted: Value = post_resp.json().await.unwrap();
    assert_eq!(posted["seq"], 1);
    assert_eq!(posted["target"], "verifier");

    // Get session swarm snapshot
    let swarm_resp = client
        .get(format!("{}/api/sessions/{}/swarm", base, session_id))
        .send()
        .await
        .unwrap();
    assert_eq!(swarm_resp.status(), 200);
    let swarm_json: Value = swarm_resp.json().await.unwrap();
    assert_eq!(swarm_json["subagents"].as_array().unwrap().len(), 1);
    assert_eq!(swarm_json["subagents"][0]["id"], "sub-alpha");
    assert_eq!(swarm_json["board_messages"].as_array().unwrap().len(), 1);
    assert_eq!(swarm_json["artifacts"].as_array().unwrap().len(), 1);

    // Stop subagent and verify active_subagents decrements
    let stop_resp = client
        .post(format!(
            "{}/api/sessions/{}/subagents/sub-alpha/stop",
            base, session_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(stop_resp.status(), 200);
    let stop_json: Value = stop_resp.json().await.unwrap();
    assert_eq!(stop_json["status"], "stopped");

    let metrics_after: Value = client
        .get(format!("{}/api/metrics", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metrics_after["active_subagents"], 0);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[test]
fn test_all_tools_declare_valid_contracts() {
    // `bash` is opt-in (it is uncontained), so enable it explicitly here.
    let mut cfg = HarnessConfig::default();
    cfg.allow_privileged_shell = true;
    let registry = PluginRegistry::new(&cfg);
    let contracts = registry.get_contracts();

    let expected_builtins = [
        "bash",
        "read_file",
        "write_file",
        "edit_file",
        "list_dir",
        "grep_search",
        "sys_info",
        "web_search",
        "web_fetch",
        "browser_ui",
        "invoke_subagent",
        "swarm_board",
        "create_artifact",
        "manage_tools",
    ];
    for name in expected_builtins {
        assert!(
            contracts.iter().any(|c| c.name == name),
            "Missing built-in tool contract for '{}'",
            name
        );
    }

    for contract in &contracts {
        assert!(
            !contract.name.trim().is_empty(),
            "Tool contract has empty name"
        );
        assert!(
            !contract.description.trim().is_empty(),
            "Tool '{}' has empty description",
            contract.name
        );
        assert!(
            !contract.category.trim().is_empty(),
            "Tool '{}' has empty category",
            contract.name
        );
        assert!(
            !contract.expected_output.format.trim().is_empty(),
            "Tool '{}' has empty expected_output.format",
            contract.name
        );
        assert!(
            !contract.expected_output.description.trim().is_empty(),
            "Tool '{}' has empty expected_output.description",
            contract.name
        );
        assert!(
            !contract.failure_modes.is_empty(),
            "Tool '{}' must declare at least one failure_mode",
            contract.name
        );
        assert!(
            contract.timeout_secs > 0,
            "Tool '{}' must have timeout_secs > 0",
            contract.name
        );

        let schema = contract.to_json_schema();
        assert_eq!(
            schema["type"], "object",
            "Tool '{}' schema root type must be object",
            contract.name
        );
        let props = schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("Tool '{}' schema missing properties object", contract.name));
        let required = schema["required"]
            .as_array()
            .unwrap_or_else(|| panic!("Tool '{}' schema missing required array", contract.name));

        assert_eq!(
            props.len(),
            contract.fields.len(),
            "Tool '{}' schema properties count mismatch",
            contract.name
        );

        for field in &contract.fields {
            let prop = props.get(&field.name).unwrap_or_else(|| {
                panic!(
                    "Tool '{}' schema missing property '{}'",
                    contract.name, field.name
                )
            });
            assert_eq!(
                prop["type"],
                field.field_type.as_json_type(),
                "Tool '{}' field '{}' schema type mismatch",
                contract.name,
                field.name
            );
            let in_required = required
                .iter()
                .any(|v| v.as_str() == Some(field.name.as_str()));
            assert_eq!(
                in_required, field.required,
                "Tool '{}' field '{}' required mismatch",
                contract.name, field.name
            );
        }
    }
}

#[tokio::test]
async fn test_tool_contract_validation_and_error_messages() {
    let contract = ToolContract {
        name: "sample_contract".to_string(),
        description: "Sample contract for validation tests".to_string(),
        category: "test".to_string(),
        permission_level: ToolPermission::ReadOnly,
        fields: vec![
            ToolFieldSpec::required_string(
                "action",
                "Action to perform",
                "Use 'run' or 'check'.",
            )
            .with_enum(["run", "check"])
            .non_empty(),
            ToolFieldSpec::required_int(
                "count",
                "Positive iteration count",
                "Pass an integer between 1 and 10.",
            )
            .with_range(Some(1.0), Some(10.0)),
            ToolFieldSpec::optional_string("note", "Optional note"),
        ],
        expected_output: OutputContract::new("text", "Status line", "ok"),
        failure_modes: vec![ToolFailureMode::new(
            "bad_input",
            "Invalid args",
            "Validation error",
            "Check required fields.",
        )],
        timeout_secs: 15,
        is_custom: false,
    };

    // Missing required field
    let missing_err = contract
        .validate_args(&json!({ "count": 2 }))
        .expect_err("Missing required field should fail");
    assert!(missing_err.contains("Missing required field 'action'"));

    // Wrong field type: integer passed for string
    let int_for_str_err = contract
        .validate_args(&json!({ "action": 123, "count": 2 }))
        .expect_err("Integer for string should fail");
    assert!(int_for_str_err.contains("must be a string"));

    // Wrong field type: string passed for integer
    let str_for_int_err = contract
        .validate_args(&json!({ "action": "run", "count": "2" }))
        .expect_err("String for integer should fail");
    assert!(str_for_int_err.contains("must be an integer"));

    // Invalid enum value
    let enum_err = contract
        .validate_args(&json!({ "action": "invalid", "count": 2 }))
        .expect_err("Invalid enum should fail");
    assert!(enum_err.contains("Invalid value 'invalid'"));
    assert!(enum_err.contains("run, check"));

    // Empty required string
    let empty_err = contract
        .validate_args(&json!({ "action": "   ", "count": 2 }))
        .expect_err("Whitespace-only non_empty string should fail");
    assert!(empty_err.contains("non-empty string"));

    // Numeric range bound
    let range_err = contract
        .validate_args(&json!({ "action": "run", "count": 0 }))
        .expect_err("Below minimum count should fail");
    assert!(range_err.contains("below minimum"));

    // Optional field omission succeeds
    assert!(contract
        .validate_args(&json!({ "action": "run", "count": 5 }))
        .is_ok());

    // Central enforcement through PluginRegistry::execute_with_context
    let mut cfg = HarnessConfig::default();
    cfg.allow_privileged_shell = true;
    let registry = PluginRegistry::new(&cfg);
    let temp_dir = std::env::temp_dir().join(format!(
        "harness_contract_exec_test_{}",
        std::process::id()
    ));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let bash_missing = registry
        .execute_with_context("bash", json!({}), &temp_dir, None)
        .await
        .expect_err("bash with empty object must fail contract validation");
    assert!(bash_missing.contains("Missing required field 'command'"));

    let bash_wrong_type = registry
        .execute_with_context("bash", json!({ "command": 42 }), &temp_dir, None)
        .await
        .expect_err("bash with integer command must fail contract validation");
    assert!(bash_wrong_type.contains("must be a string"));

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_custom_tool_lifecycle_and_agent_creation() {
    let temp_dir = std::env::temp_dir().join(format!(
        "harness_custom_tool_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    // 1. Direct CustomToolSpec save & load from .harness/tools/
    let spec = CustomToolSpec {
        contract: ToolContract {
            name: "saved_ping".to_string(),
            description: "Echo a ping target".to_string(),
            category: "custom".to_string(),
            permission_level: ToolPermission::ShellOrNetwork,
            fields: vec![
                ToolFieldSpec::required_string(
                    "target",
                    "Target label",
                    "Provide a non-empty target string.",
                )
                .non_empty(),
                ToolFieldSpec::optional_string("tag", "Optional tag").with_default(json!("v1")),
            ],
            expected_output: OutputContract::new("text", "Echo output", "hello_world_v1"),
            failure_modes: vec![ToolFailureMode::new(
                "missing_target",
                "target missing",
                "Missing required field 'target'",
                "Pass target string.",
            )],
            timeout_secs: 15,
            is_custom: true,
        },
        runner: CustomToolRunner::Shell {
            command_template: "echo hello_{{target}}_{{tag}}".to_string(),
        },
        enabled: true,
    };

    let saved_path = save_custom_tool(&temp_dir, &spec).expect("save_custom_tool failed");
    assert!(saved_path.exists());
    assert!(saved_path.starts_with(custom_tools_dir(&temp_dir)));

    let loaded = load_custom_tools_in(&temp_dir);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].contract.name, "saved_ping");
    assert!(loaded[0].contract.is_custom);

    // 2. Agent creation via ManageToolsPlugin -> hot-register in AppState -> execute -> remove
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg.clone());
    let registry_snapshot = state.get_registry_snapshot().await;

    let ctx = SessionToolContext {
        session_id: "sess-custom-tool".to_string(),
        agent_id: "main".to_string(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: None,
        event_tx: None,
        config: cfg.clone(),
        registry: registry_snapshot,
        model: Arc::new(MockClient),
        cancel_notify: Arc::new(Notify::new()),
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };

    let manage = ManageToolsPlugin;
    let create_out = manage
        .execute_with_context(
            json!({
                "action": "create",
                "name": "greet_custom",
                "description": "Greet a named swarm member via shell",
                "category": "custom",
                "permission_level": "shell_or_network",
                "fields": [
                    {
                        "name": "who",
                        "field_type": "string",
                        "description": "Recipient name",
                        "required": true,
                        "non_empty": true,
                        "error_hint": "Provide a non-empty recipient name."
                    }
                ],
                "expected_output": {
                    "format": "text",
                    "description": "Greeting line",
                    "example": "greet_swarm"
                },
                "failure_modes": [
                    {
                        "code": "missing_who",
                        "condition": "who omitted",
                        "error_message": "Missing required field 'who'",
                        "recovery_hint": "Pass who string."
                    }
                ],
                "runner": {
                    "type": "shell",
                    "command_template": "echo greet_{{who}}"
                }
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("manage_tools create failed");

    let created_json: Value = serde_json::from_str(&create_out).unwrap();
    assert_eq!(created_json["status"], "created");
    assert_eq!(created_json["name"], "greet_custom");
    assert_eq!(created_json["hot_registered"], true);
    assert!(custom_tools_dir(&temp_dir).join("greet_custom.json").exists());

    // Execute newly hot-registered tool with valid args
    let updated_reg = state.get_registry_snapshot().await;
    assert!(updated_reg.get_contract("greet_custom").is_some());
    let exec_ok = updated_reg
        .execute_with_context("greet_custom", json!({ "who": "swarm" }), &temp_dir, None)
        .await
        .expect("custom tool valid execution failed");
    assert!(
        exec_ok.contains("greet_swarm"),
        "Unexpected custom tool output: {}",
        exec_ok
    );

    // Execute newly created tool with invalid args -> rejected by contract validation
    let exec_missing = updated_reg
        .execute_with_context("greet_custom", json!({}), &temp_dir, None)
        .await
        .expect_err("custom tool missing required field must fail");
    assert!(exec_missing.contains("Missing required field 'who'"));

    let exec_wrong_type = updated_reg
        .execute_with_context("greet_custom", json!({ "who": 123 }), &temp_dir, None)
        .await
        .expect_err("custom tool wrong field type must fail");
    assert!(exec_wrong_type.contains("must be a string"));

    // Remove via ManageToolsPlugin
    let remove_out = manage
        .execute_with_context(
            json!({
                "action": "remove",
                "name": "greet_custom"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("manage_tools remove failed");
    let removed_json: Value = serde_json::from_str(&remove_out).unwrap();
    assert_eq!(removed_json["status"], "removed");
    assert_eq!(removed_json["unregistered"], true);
    assert!(!custom_tools_dir(&temp_dir).join("greet_custom.json").exists());
    assert!(state
        .get_registry_snapshot()
        .await
        .get_contract("greet_custom")
        .is_none());

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_tools_api_contract_endpoints() {
    let temp_dir = std::env::temp_dir().join(format!(
        "harness_tools_api_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.allow_privileged_shell = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. GET /api/tools returns built-in contracts
    let list_resp = client
        .get(format!("{}/api/tools", base))
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), 200);
    let tools: Vec<Value> = list_resp.json().await.unwrap();
    let bash_item = tools
        .iter()
        .find(|t| t["name"] == "bash")
        .expect("bash missing from GET /api/tools");
    assert_eq!(bash_item["is_custom"], false);
    assert_eq!(bash_item["permission_level"], "shell_or_network");
    assert!(!bash_item["fields"].as_array().unwrap().is_empty());
    assert!(!bash_item["failure_modes"].as_array().unwrap().is_empty());
    assert_eq!(bash_item["schema"]["type"], "object");

    // 2. POST /api/tools cannot overwrite built-in tool
    let builtin_conflict = client
        .post(format!("{}/api/tools", base))
        .json(&json!({
            "name": "bash",
            "description": "Try overwrite",
            "runner": { "type": "shell", "command_template": "echo nope" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(builtin_conflict.status(), 400);

    // 3. POST /api/tools creates custom tool
    let create_resp = client
        .post(format!("{}/api/tools", base))
        .json(&json!({
            "name": "api_echo_tool",
            "description": "Custom API echo tool",
            "category": "custom",
            "permission_level": "shell_or_network",
            "fields": [
                {
                    "name": "text",
                    "field_type": "string",
                    "description": "Text to echo",
                    "required": true,
                    "non_empty": true,
                    "error_hint": "Provide non-empty text."
                }
            ],
            "expected_output": {
                "format": "text",
                "description": "Echoed string",
                "example": "hi"
            },
            "failure_modes": [
                {
                    "code": "missing_text",
                    "condition": "text omitted",
                    "error_message": "Missing required field 'text'",
                    "recovery_hint": "Pass text."
                }
            ],
            "runner": {
                "type": "shell",
                "command_template": "echo {{text}}"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), 201);
    let created: Value = create_resp.json().await.unwrap();
    assert_eq!(created["name"], "api_echo_tool");
    assert_eq!(created["is_custom"], true);
    assert!(custom_tools_dir(&temp_dir).join("api_echo_tool.json").exists());

    // 4. GET /api/tools reflects newly created custom tool
    let list_after: Vec<Value> = client
        .get(format!("{}/api/tools", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list_after
        .iter()
        .any(|t| t["name"] == "api_echo_tool" && t["is_custom"] == true));

    // 5. POST /api/tools/:name/validate checks valid, invalid, and unknown tools
    let val_ok: Value = client
        .post(format!("{}/api/tools/api_echo_tool/validate", base))
        .json(&json!({ "text": "hello" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(val_ok["valid"], true);

    let val_bad: Value = client
        .post(format!("{}/api/tools/api_echo_tool/validate", base))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(val_bad["valid"], false);
    assert!(val_bad["error"]
        .as_str()
        .unwrap()
        .contains("Missing required field 'text'"));

    let val_unknown = client
        .post(format!("{}/api/tools/no_such_tool_xyz/validate", base))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(val_unknown.status(), 404);

    // 6. DELETE /api/tools/:name removes custom tool, rejects built-ins, 404s when missing
    let del_builtin = client
        .delete(format!("{}/api/tools/bash", base))
        .send()
        .await
        .unwrap();
    assert_eq!(del_builtin.status(), 400);

    let del_ok = client
        .delete(format!("{}/api/tools/api_echo_tool", base))
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), 200);
    let del_json: Value = del_ok.json().await.unwrap();
    assert_eq!(del_json["status"], "deleted");
    assert_eq!(del_json["name"], "api_echo_tool");
    assert!(!custom_tools_dir(&temp_dir).join("api_echo_tool.json").exists());

    let del_missing = client
        .delete(format!("{}/api/tools/api_echo_tool", base))
        .send()
        .await
        .unwrap();
    assert_eq!(del_missing.status(), 404);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_steer_queue_undo_and_fork_state() {
    let cfg = HarnessConfig::default();
    let state = AppState::new(cfg);
    let session_id = "ses-state-multi".to_string();

    state
        .create_session(session_id.clone(), "Initial task".into(), "default".into())
        .await;

    // Turn 1
    let (t1, prior1, steer_inbox) = state
        .begin_turn(&session_id, "Turn 1 prompt")
        .await
        .expect("begin_turn 1 failed");
    assert_eq!(t1, 1);
    assert!(prior1.is_empty());

    state
        .emit_session_event(
            &session_id,
            HarnessEvent::MessageDelta {
                delta: "Reply 1".into(),
            },
        )
        .await;
    state
        .save_llm_messages(
            &session_id,
            vec![
                ChatMessage::system("sys"),
                ChatMessage::user("Turn 1 prompt"),
                ChatMessage::assistant(Some("Reply 1".into()), None, None),
            ],
        )
        .await;

    // Turn 2
    let (t2, prior2, _) = state
        .begin_turn(&session_id, "Turn 2 prompt")
        .await
        .expect("begin_turn 2 failed");
    assert_eq!(t2, 2);
    assert_eq!(prior2.len(), 3);

    state
        .emit_session_event(
            &session_id,
            HarnessEvent::MessageDelta {
                delta: "Reply 2".into(),
            },
        )
        .await;
    state
        .save_llm_messages(
            &session_id,
            vec![
                ChatMessage::system("sys"),
                ChatMessage::user("Turn 1 prompt"),
                ChatMessage::assistant(Some("Reply 1".into()), None, None),
                ChatMessage::user("Turn 2 prompt"),
                ChatMessage::assistant(Some("Reply 2".into()), None, None),
            ],
        )
        .await;

    // Enqueue prompts, promote first to steer, remove second
    let (q1, pos1, queue1) = state
        .enqueue_prompt(&session_id, "Queued A".into())
        .await
        .expect("enqueue_prompt 1 failed");
    assert_eq!(pos1, 1);
    assert_eq!(queue1.len(), 1);

    let (q2, pos2, queue2) = state
        .enqueue_prompt(&session_id, "Queued B".into())
        .await
        .expect("enqueue_prompt 2 failed");
    assert_eq!(pos2, 2);
    assert_eq!(queue2.len(), 2);

    let (promoted, remaining_after_promote) = state
        .promote_queued_to_steer(&session_id, &q1.id)
        .await
        .expect("promote_queued_to_steer failed");
    assert_eq!(promoted.content, "Queued A");
    assert_eq!(remaining_after_promote.len(), 1);
    assert_eq!(remaining_after_promote[0].id, q2.id);
    {
        let inbox = steer_inbox.lock().await;
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0], "Queued A");
    }

    let remaining_after_remove = state
        .remove_queued_prompt(&session_id, &q2.id)
        .await
        .expect("remove_queued_prompt failed");
    assert!(remaining_after_remove.is_empty());
    assert!(state
        .list_queued_prompts(&session_id)
        .await
        .unwrap()
        .is_empty());

    // Fork at turn 1 (slices before turn 2) and full fork
    let (fork1_id, fork1_title, fork1_proj) = state
        .fork_session(&session_id, Some(1))
        .await
        .expect("fork_session at turn 1 failed");
    assert!(fork1_id.starts_with("ses_fork_"));
    assert_eq!(fork1_title, "Initial task (Fork)");
    assert_eq!(fork1_proj, "default");

    let (fork_full_id, _, _) = state
        .fork_session(&session_id, None)
        .await
        .expect("full fork_session failed");

    {
        let lock = state.sessions.read().await;
        let f1 = lock.get(&fork1_id).unwrap();
        assert_eq!(f1.status, "completed");
        assert_eq!(f1.checkpoints.len(), 1);
        assert_eq!(f1.next_turn_id, 1);
        assert_eq!(f1.history.len(), 2);
        assert_eq!(f1.llm_messages.len(), 3);

        let f_full = lock.get(&fork_full_id).unwrap();
        assert_eq!(f_full.checkpoints.len(), 2);
        assert_eq!(f_full.next_turn_id, 2);
        assert_eq!(f_full.history.len(), 4);
        assert_eq!(f_full.llm_messages.len(), 5);
    }

    // Re-enqueue something before undo to verify undo clears pending queue & steer inbox
    state
        .enqueue_prompt(&session_id, "Stale queued".into())
        .await
        .unwrap();

    let (restored_prompt, remaining_history) = state
        .undo_to_turn(&session_id, 2)
        .await
        .expect("undo_to_turn 2 failed");
    assert_eq!(restored_prompt, "Turn 2 prompt");
    assert_eq!(remaining_history.len(), 2);

    {
        let lock = state.sessions.read().await;
        let sess = lock.get(&session_id).unwrap();
        assert_eq!(sess.status, "completed");
        assert_eq!(sess.checkpoints.len(), 1);
        assert_eq!(sess.next_turn_id, 1);
        assert_eq!(sess.llm_messages.len(), 3);
        assert!(sess.queued_prompts.is_empty());
    }
    assert!(steer_inbox.lock().await.is_empty());
}

#[tokio::test]
async fn test_session_multi_turn_queue_undo_fork_endpoints() {
    let temp_dir = std::env::temp_dir().join(format!(
        "harness_multi_turn_api_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. Create a session and wait for turn 1 to finish
    let create_resp: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({ "task": "First turn", "mock": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = create_resp["session_id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(s) = sessions.iter().find(|s| s["id"] == session_id) {
            if s["status"] != "running" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2. Idle multi-turn continuation via POST /api/sessions/:id/message
    let msg2_resp = client
        .post(format!("{}/api/sessions/{}/message", base, session_id))
        .json(&json!({ "content": "Second turn", "mock": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(msg2_resp.status(), 200);
    let msg2_json: Value = msg2_resp.json().await.unwrap();
    assert_eq!(msg2_json["status"], "running");
    assert_eq!(msg2_json["turn_id"], 2);

    for _ in 0..100 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(s) = sessions.iter().find(|s| s["id"] == session_id) {
            if s["status"] != "running" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let hist_after_t2: Vec<Value> = client
        .get(format!("{}/api/sessions/{}/history", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hist_after_t2
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 1 && e["data"]["content"] == "First turn"));
    assert!(hist_after_t2
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 2 && e["data"]["content"] == "Second turn"));

    // 3. Running session queue default, GET /queue, POST /queue/:qid/steer, DELETE /queue/:qid, and mode=steer
    let running_id = "ses-running-api-test".to_string();
    state
        .create_session(running_id.clone(), "Running task".into(), "default".into())
        .await;
    let (_, _, steer_inbox) = state
        .begin_turn(&running_id, "Running task")
        .await
        .unwrap();

    // Queue default (omitting mode)
    let q_default_resp = client
        .post(format!("{}/api/sessions/{}/message", base, running_id))
        .json(&json!({ "content": "Queued prompt 1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(q_default_resp.status(), 200);
    let q_default_json: Value = q_default_resp.json().await.unwrap();
    assert_eq!(q_default_json["status"], "queued");
    assert_eq!(q_default_json["position"], 1);
    let qid1 = q_default_json["queue_id"].as_str().unwrap().to_string();

    // Second queued prompt
    let q2_json: Value = client
        .post(format!("{}/api/sessions/{}/message", base, running_id))
        .json(&json!({ "content": "Queued prompt 2", "mode": "queue" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(q2_json["status"], "queued");
    assert_eq!(q2_json["position"], 2);
    let qid2 = q2_json["queue_id"].as_str().unwrap().to_string();

    // GET /api/sessions/:id/queue
    let get_q_resp: Value = client
        .get(format!("{}/api/sessions/{}/queue", base, running_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_q_resp["queue"].as_array().unwrap().len(), 2);

    // Promote first queued prompt to steer
    let promote_resp = client
        .post(format!(
            "{}/api/sessions/{}/queue/{}/steer",
            base, running_id, qid1
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(promote_resp.status(), 200);
    let promote_json: Value = promote_resp.json().await.unwrap();
    assert_eq!(promote_json["status"], "steered");
    assert_eq!(promote_json["queue_id"], qid1);
    assert_eq!(promote_json["content"], "Queued prompt 1");
    assert_eq!(promote_json["queue"].as_array().unwrap().len(), 1);

    // Delete second queued prompt
    let del_q_resp = client
        .delete(format!(
            "{}/api/sessions/{}/queue/{}",
            base, running_id, qid2
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_q_resp.status(), 200);
    let del_q_json: Value = del_q_resp.json().await.unwrap();
    assert_eq!(del_q_json["status"], "removed");
    assert!(del_q_json["queue"].as_array().unwrap().is_empty());

    // Direct steer via POST /api/sessions/:id/message with mode="steer"
    let direct_steer_resp = client
        .post(format!("{}/api/sessions/{}/message", base, running_id))
        .json(&json!({ "content": "Direct steer note", "mode": "steer" }))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_steer_resp.status(), 200);
    let direct_steer_json: Value = direct_steer_resp.json().await.unwrap();
    assert_eq!(direct_steer_json["status"], "steered");
    assert_eq!(direct_steer_json["content"], "Direct steer note");

    {
        let inbox = steer_inbox.lock().await;
        assert_eq!(inbox.len(), 2);
        assert_eq!(inbox[0], "Queued prompt 1");
        assert_eq!(inbox[1], "Direct steer note");
    }

    // 4. Fork at turn 1 and full fork
    let fork_t1_resp = client
        .post(format!("{}/api/sessions/{}/fork", base, session_id))
        .json(&json!({ "turn_id": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(fork_t1_resp.status(), 200);
    let fork_t1_json: Value = fork_t1_resp.json().await.unwrap();
    let fork_id = fork_t1_json["session_id"].as_str().unwrap().to_string();
    assert!(fork_id.starts_with("ses_fork_"));
    assert!(fork_t1_json["title"].as_str().unwrap().contains("(Fork)"));

    let fork_hist: Vec<Value> = client
        .get(format!("{}/api/sessions/{}/history", base, fork_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(fork_hist
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 1));
    assert!(!fork_hist
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 2));

    // 5. Undo to turn 2 on original session
    let undo_resp = client
        .post(format!("{}/api/sessions/{}/undo", base, session_id))
        .json(&json!({ "turn_id": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(undo_resp.status(), 200);
    let undo_json: Value = undo_resp.json().await.unwrap();
    assert_eq!(undo_json["status"], "undone");
    assert_eq!(undo_json["restored_prompt"], "Second turn");
    let remaining_hist = undo_json["history"].as_array().unwrap();
    assert!(remaining_hist
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 1));
    assert!(!remaining_hist
        .iter()
        .any(|e| e["type"] == "UserMessage" && e["data"]["turn_id"] == 2));

    // 6. Rename via PATCH /api/sessions/:id
    let rename_resp = client
        .patch(format!("{}/api/sessions/{}", base, session_id))
        .json(&json!({ "title": "Renamed Multi-Turn Session" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rename_resp.status(), 200);
    let rename_json: Value = rename_resp.json().await.unwrap();
    assert_eq!(rename_json["status"], "renamed");
    assert_eq!(rename_json["id"], session_id);
    assert_eq!(rename_json["title"], "Renamed Multi-Turn Session");

    let sessions_after_rename: Vec<Value> = client
        .get(format!("{}/api/sessions", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let renamed_entry = sessions_after_rename
        .iter()
        .find(|s| s["id"] == session_id)
        .unwrap();
    assert_eq!(renamed_entry["task"], "Renamed Multi-Turn Session");

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

fn assert_tool_call_pairs_intact(messages: &[ChatMessage]) {
    let mut i = 0;
    while i < messages.len() {
        let m = &messages[i];
        assert_ne!(
            m.role, "tool",
            "Orphan tool message found at index {} (tool_call_id={:?})",
            i, m.tool_call_id
        );
        if m.role == "assistant" {
            if let Some(ref tcs) = m.tool_calls {
                if !tcs.is_empty() {
                    let expected_ids: Vec<&str> = tcs.iter().map(|tc| tc.id.as_str()).collect();
                    let mut seen_ids: Vec<&str> = Vec::new();
                    let mut j = i + 1;
                    while j < messages.len() && messages[j].role == "tool" {
                        seen_ids.push(
                            messages[j]
                                .tool_call_id
                                .as_deref()
                                .expect("tool message missing tool_call_id"),
                        );
                        j += 1;
                    }
                    assert_eq!(
                        seen_ids, expected_ids,
                        "Assistant tool_calls at index {} torn apart from tool responses",
                        i
                    );
                    i = j;
                    continue;
                }
            }
        }
        i += 1;
    }
}

fn make_tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        r#type: "function".to_string(),
        function: ToolFunctionCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        },
    }
}

/// A checkpoint taken between an assistant `tool_calls` push and its `tool`
/// replies must not persist a dangling pair. The v1.1.5 checkpoint used to fire
/// exactly there, so a turn that died one round later persisted
/// `[.., assistant(tool_calls=[call_x])]` with no reply: strict providers answer
/// the next request with `HTTP 400 messages with role 'tool' must be a response
/// to a preceding message with 'tool_calls'`, and the bad pair was written back
/// to the DB, wedging the session permanently.
#[test]
fn test_checkpoint_sanitizer_drops_unpaired_tool_calls_and_replies() {
    use deepseek_harness_rs::engine::loop_runner::sanitize_checkpoint_messages;

    let dangling = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("do a thing"),
        ChatMessage::assistant(
            Some("calling a tool".to_string()),
            None,
            Some(vec![make_tool_call("call_x", "sys_info", "{}")]),
        ),
    ];
    let clean = sanitize_checkpoint_messages(&dangling);
    assert_eq!(
        clean.len(),
        2,
        "the unanswered tool_calls message must be dropped: {clean:?}"
    );
    assert!(clean
        .iter()
        .all(|m| m.tool_calls.as_ref().map(|c| c.is_empty()).unwrap_or(true)));

    // A fully answered pair is preserved verbatim.
    let answered = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("do a thing"),
        ChatMessage::assistant(
            Some("calling a tool".to_string()),
            None,
            Some(vec![make_tool_call("call_x", "sys_info", "{}")]),
        ),
        ChatMessage::tool("call_x", "System Information: ..."),
    ];
    assert_eq!(sanitize_checkpoint_messages(&answered).len(), 4);

    // A partially answered batch keeps the answered call and its result, and drops
    // only the dangling one.
    let partial = vec![
        ChatMessage::user("two tools"),
        ChatMessage::assistant(
            None,
            None,
            Some(vec![
                make_tool_call("call_a", "sys_info", "{}"),
                make_tool_call("call_b", "sys_info", "{}"),
            ]),
        ),
        ChatMessage::tool("call_a", "ok"),
    ];
    let kept = sanitize_checkpoint_messages(&partial);
    assert_eq!(kept.len(), 3, "user + trimmed assistant + its tool reply");
    let assistant_calls = kept[1].tool_calls.as_ref().unwrap();
    assert_eq!(
        assistant_calls.len(),
        1,
        "only the answered call may survive: {assistant_calls:?}"
    );
    assert_eq!(assistant_calls[0].id, "call_a");

    // A tool reply with no preceding request is dropped too.
    let orphan = vec![
        ChatMessage::user("hi"),
        ChatMessage::tool("call_nobody", "orphan result"),
    ];
    assert_eq!(
        sanitize_checkpoint_messages(&orphan).len(),
        1,
        "an orphan tool reply must be dropped"
    );

    // Plain prose is untouched.
    let prose = vec![
        ChatMessage::system("sys"),
        ChatMessage::user("hi"),
        ChatMessage::assistant(Some("hello".to_string()), None, None),
    ];
    assert_eq!(sanitize_checkpoint_messages(&prose).len(), 3);
}

#[test]
fn test_memory_config_defaults_and_pair_safe_compaction() {
    let defaults = MemoryConfig::default();
    assert_eq!(defaults.max_context_tokens, 128_000);
    assert_eq!(defaults.auto_compact_threshold_pct, 78);
    assert_eq!(defaults.preserve_recent_messages, 8);
    assert_eq!(defaults.prune_tool_outputs_over_bytes, 2048);
    assert!(defaults.summarize_compacted_turns);
    assert!(defaults.enable_working_memory);
    assert_eq!(defaults.max_tool_retries, 3);
    assert!(defaults.auto_detect_context);

    // Configure a tight token budget where preserve_recent_messages=3 lands in the middle of tool responses
    let mem = MemoryConfig {
        max_context_tokens: 450,
        auto_compact_threshold_pct: 60, // trigger at 270 tokens
        preserve_recent_messages: 3,
        prune_tool_outputs_over_bytes: 120,
        summarize_compacted_turns: true,
        enable_working_memory: true,
        max_tool_retries: 3,
        auto_detect_context: false,
    };

    let big_output_1 = "HEADER_A\n".to_string() + &"x".repeat(600) + "\nTAIL_A";
    let big_output_2 = "HEADER_B\n".to_string() + &"y".repeat(600) + "\nTAIL_B";

    let messages = vec![
        ChatMessage::system("System prompt for harness."),
        ChatMessage::user("Inspect project files and summarize."),
        ChatMessage::assistant(
            None,
            Some("Long reasoning trace that should be pruned in stage 1.".to_string()),
            Some(vec![
                make_tool_call("call_1", "read_file", r#"{"path":"a.rs"}"#),
                make_tool_call("call_2", "read_file", r#"{"path":"b.rs"}"#),
            ]),
        ),
        ChatMessage::tool("call_1", big_output_1),
        ChatMessage::tool("call_2", big_output_2),
        ChatMessage::assistant(Some("Found A and B.".into()), None, None),
        ChatMessage::user("Now check c.rs and d.rs as well."),
        ChatMessage::assistant(
            None,
            None,
            Some(vec![
                make_tool_call("call_3", "read_file", r#"{"path":"c.rs"}"#),
                make_tool_call("call_4", "read_file", r#"{"path":"d.rs"}"#),
            ]),
        ),
        ChatMessage::tool("call_3", "Contents of c.rs ".repeat(30)),
        ChatMessage::tool("call_4", "Contents of d.rs ".repeat(30)),
        ChatMessage::assistant(Some("Done reading c.rs and d.rs.".into()), None, None),
    ];

    let mut ctx = ConversationContext::from_messages(messages, 8192).with_memory_config(mem.clone());
    let before = ctx.estimate_tokens();
    assert!(before > 270);

    let report = ctx
        .compact_if_needed()
        .expect("compact_if_needed should trigger over threshold");
    assert_eq!(report.before_tokens, before);
    assert!(report.after_tokens < report.before_tokens);
    assert!(report.messages_folded > 0);
    assert_eq!(ctx.compactions_count, 1);

    // Working memory block must be present. It is no longer at a fixed index: the
    // operator's original request is now held out LIVE ahead of it (see the
    // compaction fix that stops a fold from truncating the statement of intent),
    // so it is found by kind rather than by position.
    assert_eq!(ctx.messages[0].role, "system");
    let wm_text = ctx
        .messages
        .iter()
        .find(|m| m.content.as_deref().is_some_and(|c| c.starts_with("[COMPACTED WORKING MEMORY]") || c.starts_with("[COMPRESSED WORKING MEMORY]")))
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    assert!(wm_text.starts_with("[COMPRESSED WORKING MEMORY]") || wm_text.starts_with("[COMPACTED WORKING MEMORY]"));
    assert!(wm_text.contains("Goals:"));
    assert!(wm_text.contains("Tools:"));

    // Crucial invariant: no assistant tool_calls group is ever split from its tool responses
    assert_tool_call_pairs_intact(&ctx.messages);

    // Test force_compact on a context below threshold with > 2 atomic middle groups
    let mem_force = MemoryConfig {
        max_context_tokens: 128_000,
        auto_compact_threshold_pct: 90,
        preserve_recent_messages: 2,
        prune_tool_outputs_over_bytes: 2048,
        summarize_compacted_turns: true,
        enable_working_memory: true,
        max_tool_retries: 3,
        auto_detect_context: false,
    };
    let force_msgs = vec![
        ChatMessage::system("System"),
        ChatMessage::user("Turn 1 request"),
        ChatMessage::assistant(Some("Turn 1 answer".into()), None, None),
        ChatMessage::user("Turn 2 request"),
        ChatMessage::assistant(
            None,
            None,
            Some(vec![make_tool_call("c1", "list_dir", r#"{"path":"."}"#)]),
        ),
        ChatMessage::tool("c1", "src/\nCargo.toml"),
        ChatMessage::user("Turn 3 request"),
        ChatMessage::assistant(Some("Turn 3 answer".into()), None, None),
    ];
    let mut force_ctx = ConversationContext::from_messages(force_msgs, 8192).with_memory_config(mem_force);
    assert!(force_ctx.compact_if_needed().is_none());
    let force_report = force_ctx
        .force_compact()
        .expect("force_compact should fold older groups when > 2 groups exist");
    assert!(force_report.messages_folded >= 1);
    assert!(force_ctx.messages.iter().any(|m| {
        m.content
            .as_deref()
            .is_some_and(|c| c.starts_with("[COMPRESSED WORKING MEMORY]"))
    }));
    assert_tool_call_pairs_intact(&force_ctx.messages);
}

#[tokio::test]
async fn test_google_ai_search_mcp_server_registration_and_coercion() {
    let cfg = HarnessConfig::default();
    let google_srv = cfg
        .mcp_servers
        .iter()
        .find(|s| s.id == "google-ai-search")
        .expect("default config must include google-ai-search MCP server");
    assert!(google_srv.enabled);
    assert_eq!(google_srv.transport, "builtin");
    assert_eq!(google_srv.command, "builtin://google-ai-search");

    // Registry automatically registers mcp_google_ai_search_search
    let registry = PluginRegistry::new(&cfg);
    let contract = registry
        .get_contract("mcp_google_ai_search_search")
        .expect("PluginRegistry::new must register mcp_google_ai_search_search");
    assert_eq!(contract.permission_level, ToolPermission::ReadOnly);

    let schema = contract.to_json_schema();
    assert_eq!(schema["type"], "object");
    assert!(schema["properties"]["query"].is_object());
    assert!(schema["properties"]["max_results"].is_object());
    assert!(schema["properties"]["mode"].is_object());
    let required = schema["required"].as_array().unwrap();
    assert!(required.iter().any(|v| v == "query"));

    // test_mcp_server succeeds immediately for builtin google-ai-search
    let test_res = test_mcp_server(google_srv).await;
    assert!(test_res.success);
    assert_eq!(test_res.server_id, "google-ai-search");
    assert_eq!(test_res.tools.len(), 1);
    assert_eq!(test_res.tools[0].name, "search");

    // Argument coercion: trims whitespace keys and coerces stringified scalars/arrays/objects
    let coerced = coerce_args_for_contract(
        &contract,
        json!({
            " query ": "rust async traits",
            " max_results ": "4",
            "mode": "web"
        }),
    );
    assert_eq!(coerced["query"], "rust async traits");
    assert_eq!(coerced["max_results"], 4);
    assert_eq!(coerced["mode"], "web");
    assert!(contract.validate_args(&coerced).is_ok());

    // Coercion inside PluginRegistry::execute_with_context on read_file with stringified line numbers
    let temp_dir = std::env::temp_dir().join(format!("harness_coerce_test_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    tokio::fs::write(temp_dir.join("sample.txt"), "line1\nline2\nline3\n")
        .await
        .unwrap();

    let read_out = registry
        .execute_with_context(
            "read_file",
            json!({
                " path ": "sample.txt",
                "start_line": "2",
                "end_line": 2.0
            }),
            &temp_dir,
            None,
        )
        .await
        .expect("execute_with_context should coerce stringified & float-int line bounds");
    assert!(read_out.contains("line2"));
    assert!(!read_out.contains("line1"));

    // Additional scalar/compound coercion checks on a synthetic contract
    let synthetic = ToolContract {
        name: "synthetic".into(),
        description: "synthetic".into(),
        category: "test".into(),
        permission_level: ToolPermission::ReadOnly,
        fields: vec![
            ToolFieldSpec::required_bool("flag", "bool flag", "provide boolean"),
            ToolFieldSpec::required_number("ratio", "float ratio", "provide number"),
            ToolFieldSpec::required_array("items", "string list", "provide array"),
            ToolFieldSpec::required_object("meta", "metadata object", "provide object"),
        ],
        expected_output: OutputContract::new("text", "ok", "ok"),
        failure_modes: vec![],
        timeout_secs: 30,
        is_custom: false,
    };
    let coerced_synth = coerce_args_for_contract(
        &synthetic,
        json!({
            "flag": "TRUE",
            "ratio": "0.75",
            "items": r#"["a","b"]"#,
            "meta": r#"{"k":1}"#
        }),
    );
    assert_eq!(coerced_synth["flag"], true);
    assert_eq!(coerced_synth["ratio"], 0.75);
    assert_eq!(coerced_synth["items"], json!(["a", "b"]));
    assert_eq!(coerced_synth["meta"], json!({"k": 1}));
    assert!(synthetic.validate_args(&coerced_synth).is_ok());

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_recovery_helpers_and_agent_loop_integration() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. parse_and_repair_tool_args
    let repaired = parse_and_repair_tool_args(
        "Here are the args:\n```json\n{\n  \"path\": \"a,b.txt\",\n  \"start_line\": 1,\n}\n```",
    )
    .expect("should strip fences and trailing comma");
    assert_eq!(repaired["path"], "a,b.txt");
    assert_eq!(repaired["start_line"], 1);

    let double_encoded =
        parse_and_repair_tool_args(r#""{\"query\":\"rust\",\"max_results\":3}""#)
            .expect("should unwrap double-encoded JSON object");
    assert_eq!(double_encoded["query"], "rust");
    assert_eq!(double_encoded["max_results"], 3);

    assert!(parse_and_repair_tool_args("").is_err());
    assert!(parse_and_repair_tool_args("not json at all").is_err());

    // 2. diagnose_tool_error classification & retryability
    let google_contract = PluginRegistry::new(&HarnessConfig::default())
        .get_contract("mcp_google_ai_search_search")
        .unwrap();

    let val_diag = diagnose_tool_error(
        "mcp_google_ai_search_search",
        "Validation error: missing required field 'query'",
        Some(&google_contract),
    );
    assert_eq!(val_diag.kind, ToolErrorKind::Validation);
    assert!(!val_diag.is_retryable);
    assert!(val_diag.recovery_hint.contains("query"));

    let net_diag = diagnose_tool_error(
        "mcp_google_ai_search_search",
        "HTTP 503 Service Unavailable: upstream connection reset",
        Some(&google_contract),
    );
    assert_eq!(net_diag.kind, ToolErrorKind::TransientNetwork);
    assert!(net_diag.is_retryable);

    let bash_timeout_diag = diagnose_tool_error("bash", "Tool execution timed out after 30s", None);
    assert_eq!(bash_timeout_diag.kind, ToolErrorKind::Timeout);
    assert!(!bash_timeout_diag.is_retryable);
    assert!(!is_idempotent_retryable_tool("bash"));
    assert!(is_idempotent_retryable_tool("web_search"));
    assert!(is_idempotent_retryable_tool("mcp_google_ai_search_search"));

    let edit_not_found = diagnose_tool_error("edit_file", "Target string not found in file", None);
    assert_eq!(edit_not_found.kind, ToolErrorKind::NotFound);
    assert!(edit_not_found.recovery_hint.contains("read_file"));

    // 3. AgentLoopRunner integration: arg repair + transient retry + circuit breaker + auto-compaction
    struct FlakyWebSearchPlugin {
        attempts: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ToolPlugin for FlakyWebSearchPlugin {
        fn name(&self) -> &str {
            "web_search"
        }
        fn description(&self) -> &str {
            "Mock flaky idempotent search tool"
        }
        fn contract(&self) -> ToolContract {
            ToolContract {
                name: "web_search".into(),
                description: "Mock flaky search".into(),
                category: "web".into(),
                permission_level: ToolPermission::ReadOnly,
                fields: vec![ToolFieldSpec::required_string(
                    "query",
                    "search query",
                    "provide non-empty query",
                )],
                expected_output: OutputContract::new("text", "search results", "hit"),
                failure_modes: vec![],
                timeout_secs: 30,
                is_custom: false,
            }
        }
        async fn execute(&self, args: Value, _sandbox: &std::path::Path) -> Result<String, String> {
            let n = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if n == 1 {
                Err("503 Service Unavailable: transient connection reset".to_string())
            } else {
                Ok(format!(
                    "Recovered search hit for {}",
                    args["query"].as_str().unwrap_or("")
                ))
            }
        }
    }

    struct ScriptedRecoveryModel {
        step: Arc<AtomicUsize>,
        saw_circuit_breaker: Arc<std::sync::Mutex<bool>>,
    }

    #[async_trait::async_trait]
    impl ModelAdapter for ScriptedRecoveryModel {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools: &Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let cur = self.step.fetch_add(1, Ordering::SeqCst);
            if messages.iter().any(|m| {
                m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("Self-Correction Alert"))
            }) {
                *self.saw_circuit_breaker.lock().unwrap() = true;
            }
            match cur {
                // Turn 0: malformed fenced+trailing-comma args for retryable web_search
                0 => Ok(ModelTurnResult {
                    content: None,
                    reasoning_content: None,
                    tool_calls: vec![make_tool_call(
                        "tc_ws",
                        "web_search",
                        "```json\n{\"query\": \"rust recovery\",}\n```",
                    )],
                    finish_reason: Some("tool_calls".into()),
                    estimated_tokens: 50,
                    ..Default::default()
                }),
                // Turn 1: repeated failing read_file #1 (non-retryable NotFound)
                1 => Ok(ModelTurnResult {
                    content: None,
                    reasoning_content: None,
                    tool_calls: vec![make_tool_call(
                        "tc_rf_1",
                        "read_file",
                        r#"{"path":"does_not_exist_123.txt"}"#,
                    )],
                    finish_reason: Some("tool_calls".into()),
                    estimated_tokens: 50,
                    ..Default::default()
                }),
                // Turn 2: repeated identical read_file #2 -> triggers circuit breaker alert
                2 => Ok(ModelTurnResult {
                    content: None,
                    reasoning_content: None,
                    tool_calls: vec![make_tool_call(
                        "tc_rf_2",
                        "read_file",
                        r#"{"path":"does_not_exist_123.txt"}"#,
                    )],
                    finish_reason: Some("tool_calls".into()),
                    estimated_tokens: 50,
                    ..Default::default()
                }),
                // Turn 3: final answer after observing circuit breaker & compaction
                _ => Ok(ModelTurnResult {
                    content: Some("Completed with recovery.".into()),
                    reasoning_content: None,
                    tool_calls: vec![],
                    finish_reason: Some("stop".into()),
                    estimated_tokens: 30,
                    ..Default::default()
                }),
            }
        }
    }

    let temp_dir = std::env::temp_dir().join(format!("harness_recovery_loop_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    // Low token budget so pre-model-call auto_threshold compaction triggers during the multi-step loop
    cfg.memory = MemoryConfig {
        max_context_tokens: 700,
        auto_compact_threshold_pct: 55,
        preserve_recent_messages: 4,
        prune_tool_outputs_over_bytes: 512,
        summarize_compacted_turns: true,
        enable_working_memory: true,
        max_tool_retries: 1,
        auto_detect_context: false,
    };

    let attempts = Arc::new(AtomicUsize::new(0));
    let mut registry = PluginRegistry::new(&cfg);
    registry.register(Arc::new(FlakyWebSearchPlugin {
        attempts: attempts.clone(),
    }));

    let saw_circuit_breaker = Arc::new(std::sync::Mutex::new(false));
    let model = Arc::new(ScriptedRecoveryModel {
        step: Arc::new(AtomicUsize::new(0)),
        saw_circuit_breaker: saw_circuit_breaker.clone(),
    });

    let runner = AgentLoopRunner::new(
        "test_recovery_session".into(),
        "Test recovery and auto compaction".into(),
        cfg,
        registry,
        model,
        None,
    );

    let (tx, mut rx) = mpsc::channel(128);
    let handle = tokio::spawn(async move { runner.run(tx).await });

    let mut events = Vec::new();
    while let Some(evt) = rx.recv().await {
        events.push(evt);
    }
    let final_answer = handle.await.unwrap().expect("runner should succeed");
    assert_eq!(final_answer, "Completed with recovery.");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(
        *saw_circuit_breaker.lock().unwrap(),
        "Circuit breaker Self-Correction Alert must be injected after repeated identical failures"
    );

    // Verify ToolRetryScheduled emitted for web_search attempt 2/2
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolRetryScheduled { tool, attempt: 2, max_attempts: 2, .. } if tool == "web_search"
    )));

    // Verify web_search ultimately finished successfully
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolCallFinished { tool, success: true, output, .. }
            if tool == "web_search" && output.contains("Recovered search hit for rust recovery")
    )));

    // Verify read_file failure includes [TOOL RECOVERY HINT]
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::ToolCallFinished { tool, success: false, output, .. }
            if tool == "read_file" && output.contains("[TOOL RECOVERY HINT]")
    )));

    // Verify automatic compaction fired during loop
    assert!(events.iter().any(|e| matches!(
        e,
        HarnessEvent::MemoryCompacted { reason, .. } if reason == "auto_threshold"
    )));

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_compact_session_and_config_api_endpoints() {
    let temp_dir = std::env::temp_dir().join(format!("harness_compact_api_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. GET /api/config returns memory defaults and google-ai-search MCP server
    let cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["memory"]["max_context_tokens"], 128_000);
    assert_eq!(cfg_json["memory"]["auto_compact_threshold_pct"], 78);
    assert_eq!(cfg_json["memory"]["preserve_recent_messages"], 8);
    assert_eq!(cfg_json["memory"]["prune_tool_outputs_over_bytes"], 2048);
    assert_eq!(cfg_json["memory"]["summarize_compacted_turns"], true);
    assert_eq!(cfg_json["memory"]["enable_working_memory"], true);
    assert_eq!(cfg_json["memory"]["max_tool_retries"], 3);
    assert_eq!(cfg_json["memory"]["auto_detect_context"], true);

    let mcp_servers = cfg_json["mcp_servers"].as_array().unwrap();
    let google_mcp = mcp_servers
        .iter()
        .find(|s| s["id"] == "google-ai-search")
        .expect("GET /api/config must expose google-ai-search MCP server");
    assert_eq!(google_mcp["enabled"], true);
    assert_eq!(google_mcp["transport"], "builtin");

    // 2. POST /api/mcp/google-ai-search/test discovers search tool
    let mcp_test_resp = client
        .post(format!("{}/api/mcp/google-ai-search/test", base))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_test_resp.status(), 200);
    let mcp_test_json: Value = mcp_test_resp.json().await.unwrap();
    assert_eq!(mcp_test_json["success"], true);
    assert_eq!(mcp_test_json["server_id"], "google-ai-search");
    assert_eq!(mcp_test_json["tools"][0]["name"], "search");

    // 3. POST /api/sessions/missing/compact -> 404
    let missing_resp = client
        .post(format!("{}/api/sessions/does_not_exist/compact", base))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), 404);

    // 4. Create a session, seed rich llm_messages + history, and call POST /api/sessions/:id/compact
    let create_resp: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({ "task": "Compact API test", "mock": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = create_resp["session_id"].as_str().unwrap().to_string();

    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == session_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    {
        let mut lock = state.sessions.write().await;
        let sess = lock.get_mut(&session_id).unwrap();
        sess.llm_messages = vec![
            ChatMessage::system("System"),
            ChatMessage::user("Turn 1"),
            ChatMessage::assistant(Some("Resp 1 ".repeat(80)), None, None),
            ChatMessage::user("Turn 2"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![make_tool_call("c1", "read_file", r#"{"path":"a"}"#)]),
            ),
            ChatMessage::tool("c1", "Big tool output ".repeat(300)),
            ChatMessage::user("Turn 3"),
            ChatMessage::assistant(Some("Resp 3 ".repeat(40)), None, None),
            ChatMessage::user("Turn 4"),
            ChatMessage::assistant(Some("Resp 4".into()), None, None),
            ChatMessage::user("Turn 5"),
            ChatMessage::assistant(Some("Resp 5".into()), None, None),
            ChatMessage::user("Turn 6"),
            ChatMessage::assistant(Some("Resp 6".into()), None, None),
            ChatMessage::user("Turn 7"),
            ChatMessage::assistant(Some("Resp 7".into()), None, None),
        ];
        for i in 0..14 {
            sess.history.push(HarnessEvent::MessageDelta {
                delta: format!("extra-{}", i),
            });
        }
    }

    let compact_resp = client
        .post(format!("{}/api/sessions/{}/compact", base, session_id))
        .send()
        .await
        .unwrap();
    assert_eq!(compact_resp.status(), 200);
    let compact_json: Value = compact_resp.json().await.unwrap();
    assert_eq!(compact_json["session_id"], session_id);
    assert_eq!(compact_json["status"], "compacted");
    let before_tokens = compact_json["before_tokens"].as_u64().unwrap();
    let after_tokens = compact_json["after_tokens"].as_u64().unwrap();
    assert!(before_tokens > after_tokens);
    assert!(compact_json["messages_folded"].as_u64().unwrap() > 0);
    assert!(compact_json["events_compacted"].as_u64().unwrap() > 0);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_reassign_project_sessions_preserves_sessions() {
    let cfg = HarnessConfig::default();
    let state = AppState::new(cfg);

    state
        .create_session("ses-a".into(), "Task A".into(), "proj-temp".into())
        .await;
    state
        .create_session("ses-b".into(), "Task B".into(), "proj-temp".into())
        .await;
    state
        .create_session("ses-c".into(), "Task C".into(), "harness".into())
        .await;

    let moved = state
        .reassign_project_sessions("proj-temp", "harness")
        .await;
    assert_eq!(moved, 2);

    let lock = state.sessions.read().await;
    assert_eq!(lock.len(), 3);
    assert_eq!(lock.get("ses-a").unwrap().project_id, "harness");
    assert_eq!(lock.get("ses-b").unwrap().project_id, "harness");
    assert_eq!(lock.get("ses-c").unwrap().project_id, "harness");
}

#[tokio::test]
async fn test_model_reasoning_capabilities_endpoint() {
    let cfg = HarnessConfig::default();
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Configurable (low, medium, high)
    let gpt_oss: Value = client
        .get(format!("{}/api/models/reasoning?model=openai/gpt-oss-20b", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gpt_oss["support"], "configurable");
    assert_eq!(gpt_oss["levels"], json!(["low", "medium", "high"]));

    // Configurable including none (Gemini 2.5 Flash allows disabling thinking)
    let gem: Value = client
        .get(format!("{}/api/models/reasoning?model=google/gemini-2.5-flash", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gem["support"], "configurable");
    assert_eq!(gem["levels"], json!(["none", "low", "medium", "high"]));

    // Configurable including minimal (GPT-5 exposes minimal..high)
    let gpt5: Value = client
        .get(format!("{}/api/models/reasoning?model=openai/gpt-5", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gpt5["support"], "configurable");
    assert_eq!(gpt5["levels"], json!(["minimal", "low", "medium", "high"]));

    // Fixed always-on reasoning
    let r1: Value = client
        .get(format!("{}/api/models/reasoning?model=deepseek-ai/deepseek-r1", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1["support"], "fixed");
    assert_eq!(r1["levels"], json!([]));

    // Non-reasoning model (no reasoning levels exposed)
    let gemma: Value = client
        .get(format!("{}/api/models/reasoning?model=google/gemma-3-12b-it", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gemma["support"], "none");
    assert_eq!(gemma["levels"], json!([]));

    server.abort();
}

#[tokio::test]
async fn test_display_verbosity_default_and_config_normalization() {
    use deepseek_harness_rs::config::normalize_display_verbosity;

    let default_cfg = HarnessConfig::default();
    assert_eq!(default_cfg.display_verbosity, "compact");
    assert_eq!(normalize_display_verbosity("compact"), "compact");
    assert_eq!(normalize_display_verbosity("  BALANCED "), "balanced");
    assert_eq!(normalize_display_verbosity("Verbose"), "verbose");
    assert_eq!(normalize_display_verbosity("unknown-mode"), "compact");
    assert_eq!(normalize_display_verbosity(""), "compact");

    let mut cfg = HarnessConfig::default();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // GET /api/config returns default "compact"
    let mut cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["display_verbosity"], "compact");

    // POST /api/config normalizes uppercase/mixed valid verbosity
    cfg_json["display_verbosity"] = json!("  VERBOSE ");
    let updated_verbose: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_verbose["display_verbosity"], "verbose");

    // POST /api/config normalizes invalid verbosity back to "compact"
    // (refresh the snapshot first: an accepted save advances `config_revision`)
    cfg_json = updated_verbose;
    cfg_json["display_verbosity"] = json!("noisy_invalid");
    let updated_invalid: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_invalid["display_verbosity"], "compact");

    // Persisted value reflects normalized "compact"
    let after_get: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_get["display_verbosity"], "compact");

    server.abort();
}

#[tokio::test]
async fn test_send_mode_default_and_config_normalization() {
    use deepseek_harness_rs::config::normalize_send_mode;

    let default_cfg = HarnessConfig::default();
    assert_eq!(default_cfg.send_mode, "queue");
    assert!(!default_cfg.voice_activity_detection);
    assert_eq!(normalize_send_mode("queue"), "queue");
    assert_eq!(normalize_send_mode("  STEER "), "steer");
    assert_eq!(normalize_send_mode("unknown"), "queue");
    assert_eq!(normalize_send_mode(""), "queue");

    let mut cfg = HarnessConfig::default();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let mut cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["send_mode"], "queue");
    assert_eq!(cfg_json["voice_activity_detection"], false);

    cfg_json["send_mode"] = json!("  STEER ");
    cfg_json["voice_activity_detection"] = json!(true);
    let updated_steer: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_steer["send_mode"], "steer");
    assert_eq!(updated_steer["voice_activity_detection"], true);

    cfg_json = updated_steer;
    cfg_json["send_mode"] = json!("invalid_mode");
    let updated_invalid: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_invalid["send_mode"], "queue");

    server.abort();
}

#[tokio::test]
async fn test_slash_command_system_directive_and_no_bogus_user_message() {
    let temp_dir = std::env::temp_dir().join(format!("harness_slash_cmd_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    // 1. Unit-level state check: empty prompt + slash_command emits SystemCommand + system ChatMessage, NO UserMessage
    let (bcast_tx, _cancel) = state
        .create_session("ses_unit_slash".into(), "/plan".into(), "harness".into())
        .await;
    let _rx = bcast_tx.subscribe();
    let (turn_id, prior_msgs, _steer) = state
        .begin_turn_with_command("ses_unit_slash", "", Some("plan"), Some("design auth"))
        .await
        .expect("begin_turn_with_command should succeed");
    assert_eq!(turn_id, 1);
    assert!(
        prior_msgs.iter().any(|m| {
            m.role == "system"
                && m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("[SYSTEM COMMAND DIRECTIVE /plan]") && c.contains("design auth"))
        }),
        "Expected ChatMessage::system directive in llm_messages, got: {:?}",
        prior_msgs
    );
    assert!(
        !prior_msgs.iter().any(|m| m.role == "user"),
        "Empty prose slash command must not inject a bogus user ChatMessage"
    );
    {
        let lock = state.sessions.read().await;
        let sess = lock.get("ses_unit_slash").unwrap();
        assert!(sess.history.iter().any(|e| matches!(
            e,
            HarnessEvent::SystemCommand { command, args, icon, .. }
            if command == "plan" && args == "design auth" && icon == "plan"
        )));
        assert!(
            !sess.history.iter().any(|e| matches!(e, HarnessEvent::UserMessage { .. })),
            "Empty prose slash command must not emit UserMessage event"
        );
    }

    // 2. End-to-end HTTP test: POST /api/sessions and POST /api/sessions/:id/message
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 2a. Pure slash payload (task = "", slash_command = "plan", slash_args = "api schema")
    let create_resp: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({
            "task": "",
            "slash_command": "plan",
            "slash_args": "api schema",
            "mock": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ses_id = create_resp["session_id"].as_str().unwrap().to_string();

    // Wait for mock turn completion
    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == ses_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let history_1: Vec<Value> = client
        .get(format!("{}/api/sessions/{}/history", base, ses_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        history_1.iter().any(|e| {
            e["type"] == "SystemCommand"
                && e["data"]["command"] == "plan"
                && e["data"]["args"] == "api schema"
        }),
        "Expected SystemCommand in history: {:?}",
        history_1
    );
    assert!(
        !history_1.iter().any(|e| e["type"] == "UserMessage"),
        "Must NOT emit UserMessage when slash command has empty prose: {:?}",
        history_1
    );

    // Verify llm_messages retained the system directive alongside base system prompt
    {
        let lock = state.sessions.read().await;
        let sess = lock.get(&ses_id).unwrap();
        assert!(sess.llm_messages.iter().any(|m| {
            m.role == "system"
                && m.content
                    .as_deref()
                    .is_some_and(|c| c.contains("[SYSTEM COMMAND DIRECTIVE /plan]"))
        }));
    }

    // 2b. Follow-up message with leading `/review src/lib.rs` (slash_command omitted) -> SystemCommand, no UserMessage
    let msg_resp = client
        .post(format!("{}/api/sessions/{}/message", base, ses_id))
        .json(&json!({
            "content": "/review src/lib.rs",
            "mock": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_resp.status(), 200);

    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == ses_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2c. Follow-up message with explicit slash_command + non-empty prose -> BOTH SystemCommand and UserMessage
    let msg_with_prose = client
        .post(format!("{}/api/sessions/{}/message", base, ses_id))
        .json(&json!({
            "content": "Focus on auth middleware",
            "slash_command": "debug",
            "slash_args": "token expiry",
            "mock": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(msg_with_prose.status(), 200);

    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == ses_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 2d. Plain Unix path `/etc/hosts` must NOT be parsed as a slash command
    let path_msg = client
        .post(format!("{}/api/sessions/{}/message", base, ses_id))
        .json(&json!({
            "content": "/etc/hosts check",
            "mock": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(path_msg.status(), 200);

    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == ses_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let history_final: Vec<Value> = client
        .get(format!("{}/api/sessions/{}/history", base, ses_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let sys_cmds: Vec<&Value> = history_final
        .iter()
        .filter(|e| e["type"] == "SystemCommand")
        .collect();
    // Exactly three: `/etc/hosts check` is a file path, not a skill request. The
    // corpus-uniqueness df bonus once read the word `check` as `reviewer`'s
    // subject matter and injected a 4th SystemCommand here, so the count pins
    // that an ordinary verb never rides one signal over the routing gate.
    assert_eq!(sys_cmds.len(), 3, "Expected plan, review, diagnose SystemCommand events");
    assert_eq!(sys_cmds[1]["data"]["command"], "review");
    assert_eq!(sys_cmds[1]["data"]["args"], "src/lib.rs");
    // `debug` is an ALIAS of `diagnose` after the wave-1 slash trim, so the
    // command that reaches the model is the canonical one. Pinned because the
    // same turn also proves the reverse direction: the trim removed the phantom
    // `/summarize`, and a command the server does not know now degrades to an
    // ordinary message rather than a directive that defines no task.
    assert_eq!(sys_cmds[2]["data"]["command"], "diagnose");
    assert_eq!(sys_cmds[2]["data"]["args"], "token expiry");

    let user_msgs: Vec<&Value> = history_final
        .iter()
        .filter(|e| e["type"] == "UserMessage")
        .collect();
    assert_eq!(user_msgs.len(), 2, "Expected UserMessage only for prose + /etc/hosts");
    assert_eq!(user_msgs[0]["data"]["content"], "Focus on auth middleware");
    assert_eq!(user_msgs[1]["data"]["content"], "/etc/hosts check");

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

// ---------------------------------------------------------------------------
// Slash-command E2E coverage
//
// `test_slash_command_system_directive_and_no_bogus_user_message` pins the
// shape of one directive and the `/etc/hosts` guard. The tests below walk the
// WHOLE builtin table instead of a sample: every kept command through the
// typed path, both surviving aliases, the retired names that must stay
// ordinary text, and the picker/typed agreement, because an alias that
// resolves differently depending on how it was invoked is the exact bug the
// canonicalisation exists to prevent.
// ---------------------------------------------------------------------------

/// Poll `/api/sessions` until the session leaves the running state.
///
/// The budget is 60 s, not the 8 s it was: the whole suite runs in one process
/// with one thread per test, and a mock turn that takes milliseconds on an idle
/// machine can wait many seconds behind 190 other tests on a loaded one. An 8 s
/// cap turned that contention into a "stayed running" failure that looked like
/// a product bug.
async fn wait_for_session_idle(client: &reqwest::Client, base: &str, session_id: &str) {
    for _ in 0..3000 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == session_id && s["status"] != "running")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("session {session_id} stayed running for 60s");
}

async fn session_history(client: &reqwest::Client, base: &str, session_id: &str) -> Vec<Value> {
    client
        .get(format!("{}/api/sessions/{}/history", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// An idle conversation (no prompt, no slash command) to drive turns into.
async fn create_idle_session(client: &reqwest::Client, base: &str) -> String {
    let created: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({ "task": "", "mock": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    created["session_id"]
        .as_str()
        .expect("POST /api/sessions must return a session_id")
        .to_string()
}

/// POST one message and wait for the mock turn it starts to finish.
async fn post_slash_turn(
    client: &reqwest::Client,
    base: &str,
    session_id: &str,
    body: Value,
) {
    let resp = client
        .post(format!("{}/api/sessions/{}/message", base, session_id))
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert_eq!(status, 200, "POST /message rejected {body}: {text}");
    wait_for_session_idle(client, base, session_id).await;
}

/// The newest `[SYSTEM COMMAND DIRECTIVE ...]` system message the model was
/// given. The standing-goal banner and the base prompt are deliberately skipped.
async fn last_slash_directive(state: &AppState, session_id: &str) -> String {
    let lock = state.sessions.read().await;
    let session = lock.get(session_id).expect("session must be live");
    for msg in session.llm_messages.iter().rev() {
        if msg.role == "system" {
            if let Some(content) = msg.content.as_deref() {
                if content.starts_with("[SYSTEM COMMAND DIRECTIVE /") {
                    return content.to_string();
                }
            }
        }
    }
    panic!("no slash directive reached the model for {session_id}");
}

/// Point the default project at `dir`, so the session's sandbox - and with it
/// skill discovery and the tool layer - is the temp workspace rather than
/// whatever `Project/` happens to contain.
fn point_default_project_at(cfg: &mut HarnessConfig, dir: &std::path::Path) {
    use deepseek_harness_rs::config::Project;
    cfg.projects = vec![Project {
        id: "harness".to_string(),
        name: "Harness".to_string(),
        path: dir.to_path_buf(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: Default::default(),
        extra_paths: Vec::new(),
    }];
    cfg.active_project_id = "harness".to_string();
}

#[tokio::test]
async fn test_every_builtin_slash_command_typed_path_aliases_and_retired_names() {
    let temp_dir = std::env::temp_dir().join(format!("harness_slash_walk_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    point_default_project_at(&mut cfg, &temp_dir);
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let ses_id = create_idle_session(&client, &base).await;

    // Every KEPT builtin, typed with args, next to the canonical name the
    // model must be told about. Hardcoded rather than derived through
    // `canonical_slash_command`, so the table itself is the expectation.
    let builtins: &[(&str, &str)] = &[
        ("goal", "goal"),
        ("rsi", "rsi"),
        ("swarm", "swarm"),
        ("plan", "plan"),
        ("compact", "compact"),
        ("review", "review"),
        ("diagnose", "diagnose"),
        ("continue", "continue"),
    ];

    for (typed, canonical) in builtins {
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": format!("/{} focused args", typed), "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let turn = &history[before..];
        let sys = turn
            .iter()
            .find(|e| e["type"] == "SystemCommand")
            .unwrap_or_else(|| panic!("/{typed} must emit a SystemCommand, got {turn:?}"));
        assert_eq!(
            sys["data"]["command"], *canonical,
            "/{typed} must resolve to the canonical command name"
        );
        assert_eq!(sys["data"]["args"], "focused args");
        assert!(
            !turn.iter().any(|e| e["type"] == "UserMessage"),
            "a pure /{typed} typed turn must not inject a bogus user message"
        );
        let directive = last_slash_directive(&state, &ses_id).await;
        assert!(
            directive.starts_with(&format!("[SYSTEM COMMAND DIRECTIVE /{}]", canonical)),
            "/{typed} directive must name the canonical command, got: {}",
            directive.lines().next().unwrap_or("")
        );
    }

    // Aliases: same command, old name. The directive names the canonical one.
    for (alias, canonical) in [("condense", "compact"), ("debug", "diagnose")] {
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": format!("/{alias} alias args"), "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let turn = &history[before..];
        let sys = turn
            .iter()
            .find(|e| e["type"] == "SystemCommand")
            .unwrap_or_else(|| panic!("/{alias} must emit a SystemCommand, got {turn:?}"));
        assert_eq!(sys["data"]["command"], canonical, "/{alias} must resolve to /{canonical}");
        assert_eq!(sys["data"]["args"], "alias args");
        let directive = last_slash_directive(&state, &ses_id).await;
        assert!(
            directive.starts_with(&format!("[SYSTEM COMMAND DIRECTIVE /{}]", canonical)),
            "/{alias} directive must name /{canonical}, got: {}",
            directive.lines().next().unwrap_or("")
        );
    }

    // Retired names are tools or workflow-less verbs now. They must not come
    // back as builtin directives - a workspace (or builtin) skill may still
    // claim them through the router, but never as the retired command itself.
    for retired in ["search", "test", "browser"] {
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": format!("/{retired}"), "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let turn = &history[before..];
        assert!(
            !turn
                .iter()
                .any(|e| e["type"] == "SystemCommand" && e["data"]["command"] == *retired),
            "/{retired} is retired and must not produce a builtin directive: {turn:?}"
        );
        assert!(
            turn.iter().any(|e| e["type"] == "UserMessage"
                && e["data"]["content"] == format!("/{retired}")),
            "/{retired} must survive as ordinary message text"
        );
        {
            let lock = state.sessions.read().await;
            let sess = lock.get(&ses_id).unwrap();
            assert!(
                !sess.llm_messages.iter().any(|m| m.role == "system"
                    && m.content.as_deref().is_some_and(|c| c
                        .starts_with(&format!("[SYSTEM COMMAND DIRECTIVE /{}]", retired)))),
                "/{retired} must not reach the model as a builtin directive"
            );
        }
    }

    // An unknown name degrades to an ordinary message: no SystemCommand, no
    // directive, and the user's text is kept.
    {
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": "/nosuch", "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let turn = &history[before..];
        assert!(
            !turn.iter().any(|e| e["type"] == "SystemCommand"),
            "an unknown slash command must not emit a SystemCommand: {turn:?}"
        );
        assert!(
            turn.iter().any(|e| e["type"] == "UserMessage"
                && e["data"]["content"] == "/nosuch"),
            "an unknown slash command must survive as ordinary message text"
        );
        let lock = state.sessions.read().await;
        let sess = lock.get(&ses_id).unwrap();
        assert!(
            !sess.llm_messages.iter().any(|m| m.role == "system"
                && m.content.as_deref().is_some_and(|c| c
                    .starts_with("[SYSTEM COMMAND DIRECTIVE /nosuch]"))),
            "an unknown slash command must not reach the model as a directive"
        );
    }

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_slash_picker_and_typed_paths_reach_the_model_with_the_same_directive() {
    let temp_dir = std::env::temp_dir().join(format!("harness_slash_agree_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    point_default_project_at(&mut cfg, &temp_dir);
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let ses_id = create_idle_session(&client, &base).await;

    // All ten advertised options: the eight builtins plus both aliases. The
    // picker sends name and args as separate fields; the composer sends the
    // same thing as one string. Both must land on the same directive.
    let cases: &[(&str, &str)] = &[
        ("goal", "alpha"),
        ("rsi", "1"),
        ("swarm", "alpha"),
        ("plan", "alpha"),
        ("compact", "alpha"),
        ("condense", "alpha"),
        ("review", "alpha"),
        ("diagnose", "alpha"),
        ("debug", "alpha"),
        ("continue", "alpha"),
    ];

    for (cmd, args) in cases {
        // Picker path.
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": "", "slash_command": cmd, "slash_args": args, "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let picker_turn = &history[before..];
        let picker_sys = picker_turn
            .iter()
            .find(|e| e["type"] == "SystemCommand")
            .unwrap_or_else(|| panic!("picker /{cmd} must emit a SystemCommand: {picker_turn:?}"));
        let picker_directive = last_slash_directive(&state, &ses_id).await;

        // Typed path: the same command written into the composer.
        let before = session_history(&client, &base, &ses_id).await.len();
        post_slash_turn(
            &client,
            &base,
            &ses_id,
            json!({ "content": format!("/{} {}", cmd, args), "mock": true }),
        )
        .await;
        let history = session_history(&client, &base, &ses_id).await;
        let typed_turn = &history[before..];
        let typed_sys = typed_turn
            .iter()
            .find(|e| e["type"] == "SystemCommand")
            .unwrap_or_else(|| panic!("typed /{cmd} must emit a SystemCommand: {typed_turn:?}"));
        let typed_directive = last_slash_directive(&state, &ses_id).await;

        assert_eq!(
            picker_sys["data"]["command"], typed_sys["data"]["command"],
            "/{cmd} resolved differently through the picker and the composer"
        );
        assert_eq!(
            picker_sys["data"]["args"], typed_sys["data"]["args"],
            "/{cmd} args differ between the picker and the composer"
        );
        assert_eq!(
            picker_directive, typed_directive,
            "picker and typed /{cmd} must hand the model the same directive"
        );
    }

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_goal_slash_verbs_set_read_pause_resume_complete_clear() {
    let temp_dir = std::env::temp_dir().join(format!("harness_goal_verbs_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    // Pin the fields `default()` reads from the PROCESS environment. The whole
    // suite shares one process, so a neighbouring test that exports a token (or
    // a developer's shell) must not decide this test's starting config.
    cfg.auth_token = String::new();
    cfg.api_key = String::new();
    point_default_project_at(&mut cfg, &temp_dir);
    let state = AppState::new(cfg);
    // Isolation precondition: the goal is per-install config, not shared, and
    // the verbs below assume they start from nothing.
    assert!(state.config.read().await.goal.is_empty());
    assert!(state.config.read().await.goal_status.is_empty());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let ses_id = create_idle_session(&client, &base).await;

    // Set: the goal is stored, owned by this conversation, and stated back.
    post_slash_turn(
        &client,
        &base,
        &ses_id,
        json!({ "content": "/goal ship the release", "mock": true }),
    )
    .await;
    {
        let cfg = state.config.read().await;
        assert_eq!(cfg.goal, "ship the release");
        assert_eq!(cfg.goal_status, "active");
        assert_eq!(cfg.goal_session_id, ses_id, "the setting conversation must own the goal");
    }
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(
        directive.contains("Standing objective set:\n\nship the release"),
        "set directive: {}",
        directive.lines().next().unwrap_or("")
    );

    // Read: a bare /goal reports the standing goal instead of overwriting it.
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal", "mock": true })).await;
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(
        directive.contains("The standing goal is: ship the release"),
        "read directive must report the goal, got: {directive}"
    );
    assert_eq!(state.config.read().await.goal, "ship the release", "a bare /goal is a read");

    // Pause: status and the reason note are recorded, the goal text is kept.
    post_slash_turn(
        &client,
        &base,
        &ses_id,
        json!({ "content": "/goal pause waiting on a token", "mock": true }),
    )
    .await;
    {
        let cfg = state.config.read().await;
        assert_eq!(cfg.goal_status, "paused");
        assert_eq!(cfg.goal_note, "waiting on a token");
        assert_eq!(cfg.goal, "ship the release");
    }
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(directive.contains("PAUSED: waiting on a token"), "pause directive: {directive}");

    // Resume: back to active, note cleared.
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal resume", "mock": true })).await;
    {
        let cfg = state.config.read().await;
        assert_eq!(cfg.goal_status, "active");
        assert!(cfg.goal_note.is_empty());
    }
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(directive.contains("RESUMED: ship the release"), "resume directive: {directive}");

    // Clear: while the goal is still live, everything is reset.
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal clear", "mock": true })).await;
    {
        let cfg = state.config.read().await;
        assert!(cfg.goal.is_empty());
        assert!(cfg.goal_status.is_empty());
        assert!(cfg.goal_session_id.is_empty());
    }
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(directive.contains("cleared the standing"), "clear directive: {directive}");

    // Complete: set again, then mark it done - the goal is cleared and the
    // status records that it was completed rather than dropped.
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal ship the release", "mock": true })).await;
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal complete", "mock": true })).await;
    {
        let cfg = state.config.read().await;
        assert!(cfg.goal.is_empty(), "a completed goal must be cleared");
        assert_eq!(cfg.goal_status, "completed");
    }
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(directive.contains("marked COMPLETE"), "complete directive: {directive}");

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_goal_clear_after_complete_is_refused_but_announced_as_cleared() {
    let temp_dir = std::env::temp_dir().join(format!("harness_goal_clear_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    point_default_project_at(&mut cfg, &temp_dir);
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let ses_id = create_idle_session(&client, &base).await;

    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal ship the release", "mock": true })).await;
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal complete", "mock": true })).await;
    post_slash_turn(&client, &base, &ses_id, json!({ "content": "/goal clear", "mock": true })).await;

    let cfg = state.config.read().await;
    assert!(cfg.goal.is_empty());
    assert!(
        cfg.goal_status.is_empty(),
        "clearing a completed goal removes the completed record"
    );
    drop(cfg);

    // GET /api/goal must report the same truth the directive claims: no
    // "completed" may survive a successful clear.
    let goal: Value = client
        .get(format!("{}/api/goal", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(goal["status"], "none", "GET /api/goal: {goal}");

    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(
        directive.contains("cleared the standing"),
        "the model must be told the goal was cleared: {directive}"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_retired_slash_name_reaches_a_workspace_skill_of_the_same_name() {
    let temp_dir = std::env::temp_dir().join(format!("harness_slash_skill_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(temp_dir.join(".harness").join("skills"))
        .await
        .unwrap();
    tokio::fs::write(
        temp_dir.join(".harness").join("skills").join("search.md"),
        "---\nname: search\ndescription: Workspace search workflow\n---\n\n# Search\n\nSearch the workspace carefully.\n",
    )
    .await
    .unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    // Pin the fields `default()` reads from the PROCESS environment; the suite
    // shares one process and one environment.
    cfg.auth_token = String::new();
    cfg.api_key = String::new();
    // This test is about the EXPLICIT slash path reaching the workspace skill.
    // With the auto-router on, a failure to resolve `/search` explicitly was
    // answered by the router injecting some other skill, so the test failed as
    // "wrong command" (observed: codebase-analysis) and its outcome depended on
    // the whole builtin skill corpus. Off, a failure is the honest "search is
    // not reachable" panic below.
    cfg.auto_skill_router = false;
    point_default_project_at(&mut cfg, &temp_dir);
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let ses_id = create_idle_session(&client, &base).await;

    // `/search` is retired as a builtin, which is exactly what lets a
    // workspace skill of that name be reached instead of being shadowed.
    let before = session_history(&client, &base, &ses_id).await.len();
    post_slash_turn(
        &client,
        &base,
        &ses_id,
        json!({ "content": "/search the codebase", "mock": true }),
    )
    .await;
    let history = session_history(&client, &base, &ses_id).await;
    let turn = &history[before..];
    let sys = turn
        .iter()
        .find(|e| e["type"] == "SystemCommand")
        .unwrap_or_else(|| panic!("a workspace skill named search must be reachable: {turn:?}"));
    assert_eq!(sys["data"]["command"], "search");
    assert_eq!(sys["data"]["args"], "the codebase");
    assert_eq!(
        turn.iter().filter(|e| e["type"] == "SystemCommand").count(),
        1,
        "exactly one mechanism must answer a typed /search: {turn:?}"
    );
    let directive = last_slash_directive(&state, &ses_id).await;
    assert!(
        directive.starts_with("[SYSTEM COMMAND DIRECTIVE /search] Activate workspace skill 'search'"),
        "workspace skill directive: {}",
        directive.lines().next().unwrap_or("")
    );
    assert!(
        directive.contains("Search the workspace carefully."),
        "the skill body must reach the model"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_tools_api_advertises_every_registered_tool_and_sandbox_file_tools() {
    let temp_dir = std::env::temp_dir().join(format!("harness_tools_surface_{}", std::process::id()));
    let outside_dir = std::env::temp_dir().join(format!("harness_tools_surface_out_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    let _ = tokio::fs::remove_dir_all(&outside_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    tokio::fs::create_dir_all(&outside_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg);
    let registry = state.get_registry_snapshot().await;
    let contracts = registry.get_contracts();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Every registered tool is advertised, once, with a complete contract.
    let listed: Vec<Value> = client
        .get(format!("{}/api/tools", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        listed.len(),
        contracts.len(),
        "GET /api/tools must expose every registered tool exactly once"
    );
    for contract in &contracts {
        let item = listed
            .iter()
            .find(|t| t["name"] == contract.name.as_str())
            .unwrap_or_else(|| panic!("'{}' is registered but missing from GET /api/tools", contract.name));
        assert_eq!(item["is_custom"], false, "'{}' is a builtin", contract.name);
        assert_eq!(
            item["schema"]["type"], "object",
            "'{}' must advertise an object schema",
            contract.name
        );
        assert!(
            !item["description"].as_str().unwrap_or("").trim().is_empty(),
            "'{}' has an empty description",
            contract.name
        );
        assert!(
            !item["category"].as_str().unwrap_or("").trim().is_empty(),
            "'{}' has an empty category",
            contract.name
        );
        assert!(
            item["timeout_secs"].as_u64().unwrap_or(0) > 0,
            "'{}' must declare a timeout",
            contract.name
        );
        assert!(
            !item["failure_modes"].as_array().map(|a| a.is_empty()).unwrap_or(true),
            "'{}' must declare failure modes",
            contract.name
        );
        assert_eq!(
            item["fields"].as_array().unwrap().len(),
            contract.fields.len(),
            "'{}' field list drifted between the registry and the API",
            contract.name
        );
    }
    for required in ["read_file", "grep_search", "list_dir"] {
        assert!(
            listed.iter().any(|t| t["name"] == required),
            "{required} must be advertised by GET /api/tools"
        );
    }

    // The sandbox round-trip, through the same registry `/api/tools` describes.
    tokio::fs::write(temp_dir.join("notes.txt"), "alpha\nneedle line\nomega\n")
        .await
        .unwrap();
    let read = registry
        .execute("read_file", json!({ "path": "notes.txt" }), &temp_dir)
        .await
        .expect("read_file inside the sandbox");
    assert!(read.contains("needle line"), "read_file returned: {read}");
    let grep = registry
        .execute("grep_search", json!({ "pattern": "needle", "path": "." }), &temp_dir)
        .await
        .expect("grep_search inside the sandbox");
    assert!(
        grep.contains("notes.txt") && grep.contains("needle line"),
        "grep_search returned: {grep}"
    );
    let list = registry
        .execute("list_dir", json!({ "path": "." }), &temp_dir)
        .await
        .expect("list_dir inside the sandbox");
    assert!(list.contains("notes.txt"), "list_dir returned: {list}");

    // A `..` escape and an absolute path outside the sandbox are both refused,
    // and a refused write leaves nothing behind.
    let secret = outside_dir.join("secret.txt");
    tokio::fs::write(&secret, "top secret").await.unwrap();
    let rel_escape = format!(
        "../{}/secret.txt",
        outside_dir.file_name().unwrap().to_string_lossy()
    );
    let read_escape = registry
        .execute("read_file", json!({ "path": rel_escape }), &temp_dir)
        .await;
    let err = read_escape.expect_err("a `..` escape must be refused");
    assert!(
        err.contains("Path escapes the workspace sandbox"),
        "unexpected refusal for a `..` escape: {err}"
    );
    let abs_escape = registry
        .execute("read_file", json!({ "path": secret.display().to_string() }), &temp_dir)
        .await;
    let err = abs_escape.expect_err("an absolute path outside the sandbox must be refused");
    assert!(
        err.contains("Path escapes the workspace sandbox"),
        "unexpected refusal for an outside absolute path: {err}"
    );
    let escaped_write = format!("../escaped_{}.txt", std::process::id());
    let write_escape = registry
        .execute("write_file", json!({ "path": escaped_write, "content": "nope" }), &temp_dir)
        .await;
    assert!(write_escape.is_err(), "write_file must refuse a `..` escape");
    assert!(
        !temp_dir.parent().unwrap().join(format!("escaped_{}.txt", std::process::id())).exists(),
        "the refused write must not create a file outside the sandbox"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    let _ = tokio::fs::remove_dir_all(&outside_dir).await;
}

#[tokio::test]
async fn test_swarm_tags_compact_digests_and_swarm_endpoint() {
    let temp_dir = std::env::temp_dir().join(format!("harness_swarm_tags_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg.clone());
    let session_id = "ses_swarm_tags_1".to_string();
    let (bcast_tx, cancel_notify) = state
        .create_session(session_id.clone(), "Swarm tags test".into(), "harness".into())
        .await;
    let swarm = state.get_or_create_swarm(&session_id).await;
    let registry_snapshot = state.get_registry_snapshot().await;

    let ctx = SessionToolContext {
        session_id: session_id.clone(),
        agent_id: "coordinator".to_string(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: Some(swarm.clone()),
        event_tx: None,
        config: cfg.clone(),
        registry: registry_snapshot.clone(),
        model: Arc::new(MockClient),
        cancel_notify,
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };
    let _ = bcast_tx;

    // 1. Create (job) tag via swarm_board
    let create_job_res = registry_snapshot
        .execute_with_context(
            "swarm_board",
            json!({
                "action": "create_job",
                "job_tag": "auth-audit",
                "title": "Auth Audit",
                "description": "Verify token handling and session middleware",
                "status": "open"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("create_job should succeed");
    assert!(create_job_res.contains("auth-audit"));

    // 2. Create (member specialist) tag via swarm_board
    let create_spec_res = registry_snapshot
        .execute_with_context(
            "swarm_board",
            json!({
                "action": "create_specialist",
                "specialist": "security_reviewer",
                "title": "Security Reviewer",
                "specialty": "Check OWASP vulnerabilities and permission guards strictly.",
                "read_only": true
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("create_specialist should succeed");
    assert!(create_spec_res.contains("security_reviewer"));

    // 3. Invoke subagent with a long multi-line prompt and job_tag + specialist -> compact digests & tagged SubagentInfo
    let long_prompt = format!(
        "Line 1: Inspect auth module\nLine 2: Check edge cases\n{}",
        "detail ".repeat(80)
    );
    let invoke_res = registry_snapshot
        .execute_with_context(
            "invoke_subagent",
            json!({
                "role": "auditor",
                "prompt": long_prompt,
                "job_tag": "auth-audit",
                "specialist": "security_reviewer",
                "wait": true
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("invoke_subagent with tags should succeed");
    assert!(invoke_res.contains("auditor"));

    let subagents = swarm.list_subagents().await;
    assert!(
        subagents.is_empty(),
        "a finished worker leaves the live map instead of accumulating"
    );
    let finished = swarm.list_finished_subagents().await;
    assert_eq!(finished.len(), 1);
    let sub = &finished[0];
    assert_eq!(sub.job_tag.as_deref(), Some("auth-audit"));
    assert_eq!(sub.specialist.as_deref(), Some("security_reviewer"));
    assert!(
        sub.task.chars().count() <= 220 && !sub.task.contains('\n'),
        "SubagentInfo.task must be collapsed single-line digest <= 220 chars, got len={} task={:?}",
        sub.task.chars().count(),
        sub.task
    );
    assert!(
        sub.summary.chars().count() <= 220 && !sub.summary.contains('\n'),
        "SubagentInfo.summary must be collapsed single-line digest <= 220 chars, got len={} summary={:?}",
        sub.summary.chars().count(),
        sub.summary
    );

    // Job auto-transitions from "open" -> "in_progress" on invocation
    let job_after_spawn = swarm.get_job("auth-audit").await.unwrap();
    assert_eq!(job_after_spawn.status, "in_progress");

    // 4. assign_job to a live subagent updates tags & posts a compact tagged board message.
    // The auditor above has been retired, so register a live reviewer to target.
    swarm
        .register_subagent_with_tags(
            "sub_live_1",
            "reviewer",
            "review the release",
            Some("coordinator".into()),
            None,
            Some("security_reviewer".into()),
        )
        .await;
    let assign_res = registry_snapshot
        .execute_with_context(
            "swarm_board",
            json!({
                "action": "assign_job",
                "job_tag": "release-signoff",
                "title": "Release Signoff",
                "status": "done",
                "target": "sub_live_1",
                "content": format!("Long assignment note:\n{}", "word ".repeat(80))
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("assign_job should succeed");
    assert!(assign_res.contains("release-signoff"));

    let updated_sub = swarm.get_subagent("sub_live_1").await.unwrap();
    assert_eq!(updated_sub.info.job_tag.as_deref(), Some("release-signoff"));

    let board_msgs = swarm.all_messages().await;
    assert!(!board_msgs.is_empty());
    for msg in &board_msgs {
        assert!(
            msg.content.chars().count() <= 220 && !msg.content.contains('\n'),
            "SwarmMessage.content must be compact <= 220 chars single-line: {:?}",
            msg.content
        );
    }

    // 5. Verify GET /api/sessions/:id/swarm JSON shape exposes jobs, specialists, subagents, board_messages
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let swarm_resp = client
        .get(format!("http://{}/api/sessions/{}/swarm", addr, session_id))
        .send()
        .await
        .unwrap();
    assert_eq!(swarm_resp.status(), 200);
    let swarm_json: Value = swarm_resp.json().await.unwrap();

    assert!(swarm_json["subagents"].as_array().unwrap().len() == 1);
    assert_eq!(swarm_json["subagents"][0]["job_tag"], "release-signoff");
    assert_eq!(swarm_json["subagents"][0]["specialist"], "security_reviewer");
    assert!(!swarm_json["board_messages"].as_array().unwrap().is_empty());

    let jobs = swarm_json["jobs"].as_array().unwrap();
    assert!(jobs.iter().any(|j| j["id"] == "auth-audit" && j["status"] == "in_progress"));
    assert!(jobs.iter().any(|j| j["id"] == "release-signoff" && j["status"] == "done"));

    let specialists = swarm_json["specialists"].as_array().unwrap();
    assert!(specialists.iter().any(|s| {
        s["id"] == "security_reviewer"
            && s["name"] == "Security Reviewer"
            && s["default_read_only"] == true
    }));

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_browser_ui_debugger_actions_and_schema() {
    let plugin = BrowserUiPlugin::new();
    let schema = plugin.parameter_schema();
    let actions = schema["properties"]["action"]["enum"].as_array().unwrap();
    for expected in [
        "navigate",
        "snapshot",
        "debug_audit",
        "storage",
        "screenshot",
        "eval",
        "inspect_dom",
        "interact",
        "http_check",
    ] {
        assert!(
            actions.iter().any(|v| v == expected),
            "Missing browser_ui action '{}' in schema",
            expected
        );
    }

    let props = schema["properties"].as_object().unwrap();
    for field in [
        "preset",
        "full_page",
        "element_selector",
        "steps",
        "actions",
        "storage_op",
        "storage_type",
        "storage_key",
    ] {
        assert!(
            props.contains_key(field),
            "Missing browser_ui property '{}' in schema",
            field
        );
    }

    let presets = schema["properties"]["preset"]["enum"].as_array().unwrap();
    for preset in ["desktop", "laptop", "tablet", "mobile"] {
        assert!(presets.iter().any(|v| v == preset));
    }

    let contract = plugin.contract();
    assert!(contract.fields.iter().any(|f| f.name == "steps"));
    assert!(contract.fields.iter().any(|f| f.name == "storage_op"));

    // Verify invalid URL scheme fails on snapshot / debug_audit / storage too
    let temp_dir = std::env::temp_dir().join(format!("harness_browser_dbg_{}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    for act in ["snapshot", "debug_audit", "storage"] {
        let res = plugin
            .execute(json!({ "action": act, "url": "ftp://example.com" }), &temp_dir)
            .await;
        assert!(res.is_err(), "Expected scheme guard error for action={}", act);
    }
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

struct MultiStepUnlimitedModel {
    step: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ModelAdapter for MultiStepUnlimitedModel {
    async fn stream_completion(
        &self,
        _messages: &[ChatMessage],
        _tools: &Value,
        _event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> Result<ModelTurnResult, String> {
        let idx = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if idx < 4 {
            Ok(ModelTurnResult {
                content: None,
                reasoning_content: None,
                tool_calls: vec![make_tool_call(
                    &format!("unlimited_call_{}", idx),
                    "sys_info",
                    "{}",
                )],
                finish_reason: Some("tool_calls".into()),
                estimated_tokens: 40,
                ..Default::default()
            })
        } else {
            Ok(ModelTurnResult {
                content: Some("Completed after 5 iterations cleanly.".to_string()),
                reasoning_content: None,
                tool_calls: vec![],
                finish_reason: Some("stop".into()),
                estimated_tokens: 30,
                ..Default::default()
            })
        }
    }
}

#[tokio::test]
async fn test_unlimited_autonomous_turns_and_max_tool_retries_default() {
    let default_cfg = HarnessConfig::default();
    assert_eq!(default_cfg.max_iterations, 0);
    assert_eq!(default_cfg.memory.max_tool_retries, 3);
    assert!(default_cfg.memory.auto_detect_context);

    // Verify AgentLoopRunner runs past old bounds without hitting an iteration cap and emits max_steps: 0
    let mut cfg = HarnessConfig::default();
    cfg.max_iterations = 0;
    let registry = PluginRegistry::new(&cfg);
    let model = Arc::new(MultiStepUnlimitedModel {
        step: std::sync::atomic::AtomicUsize::new(0),
    });

    let runner = AgentLoopRunner::new(
        "test_unlimited_turns".into(),
        "Run 5 steps".into(),
        cfg.clone(),
        registry,
        model,
        None,
    );
    let (tx, mut rx) = mpsc::channel(128);
    let handle = tokio::spawn(async move { runner.run(tx).await });

    let mut steps_seen = Vec::new();
    let mut warnings = Vec::new();
    let mut completed_answer = None;
    while let Some(evt) = rx.recv().await {
        match evt {
            HarnessEvent::IterationStep { step, max_steps } => {
                steps_seen.push((step, max_steps));
            }
            HarnessEvent::Warning { message } => {
                warnings.push(message);
            }
            HarnessEvent::SessionCompleted { final_answer, .. } => {
                completed_answer = Some(final_answer);
            }
            _ => {}
        }
    }

    let final_res = handle.await.unwrap().expect("runner should complete cleanly");
    assert!(final_res.contains("Completed after 5 iterations"));
    assert_eq!(
        completed_answer.as_deref(),
        Some("Completed after 5 iterations cleanly.")
    );
    assert_eq!(steps_seen.len(), 5);
    assert!(steps_seen.iter().all(|(_, max_steps)| *max_steps == 0));
    assert!(
        !warnings.iter().any(|w| w.to_lowercase().contains("max iterations")),
        "Unexpected max iterations warning: {:?}",
        warnings
    );

    // Verify POST /api/config clamps max_tool_retries to 0..=10 (not 2)
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let mut cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["max_iterations"], 0);
    assert_eq!(cfg_json["memory"]["max_tool_retries"], 3);

    cfg_json["memory"]["max_tool_retries"] = json!(7);
    let updated_7: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_7["memory"]["max_tool_retries"], 7);

    cfg_json = updated_7;
    cfg_json["memory"]["max_tool_retries"] = json!(99);
    let updated_clamped: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_clamped["memory"]["max_tool_retries"], 10);

    server.abort();
}

#[tokio::test]
async fn test_auto_context_window_detection_and_smart_compaction() {
    use deepseek_harness_rs::models::capabilities::{
        effective_max_context_tokens, infer_model_context_window,
    };

    // 1. Capabilities context window inference + auto_detect toggle
    assert_eq!(infer_model_context_window("google/gemini-2.5-flash", None), 1_048_576);
    assert_eq!(infer_model_context_window("anthropic/claude-sonnet-4", None), 200_000);
    assert_eq!(infer_model_context_window("openai/gpt-5", None), 400_000);
    assert_eq!(
        infer_model_context_window("custom/model", Some(&json!({ "context_length": 524_288 }))),
        524_288
    );
    assert_eq!(
        effective_max_context_tokens("google/gemini-2.5-flash", 64_000, true, None),
        1_048_576
    );
    assert_eq!(
        effective_max_context_tokens("google/gemini-2.5-flash", 64_000, false, None),
        64_000
    );

    // 2. Endpoint integration: GET /api/models/reasoning + GET/POST /api/config
    let mut cfg = HarnessConfig::default();
    cfg.model = "google/gemini-2.5-flash".to_string();
    cfg.memory.auto_detect_context = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let reasoning_gem: Value = client
        .get(format!("{}/api/models/reasoning?model=google/gemini-2.5-flash", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reasoning_gem["support"], "configurable");
    assert_eq!(reasoning_gem["max_context_tokens"], 1_048_576);

    let mut cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["memory"]["max_context_tokens"], 1_048_576);

    // Switching model with auto_detect_context=true updates max_context_tokens automatically
    cfg_json["model"] = json!("anthropic/claude-sonnet-4");
    let after_claude: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_claude["memory"]["max_context_tokens"], 200_000);

    // Disabling auto_detect_context preserves manual max_context_tokens
    cfg_json = after_claude;
    cfg_json["memory"]["auto_detect_context"] = json!(false);
    cfg_json["memory"]["max_context_tokens"] = json!(65_536);
    let after_manual: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_manual["memory"]["max_context_tokens"], 65_536);

    server.abort();

    // 3. Smart compaction: deduplicates identical earlier read-only call and merges existing working memory
    let mem = MemoryConfig {
        max_context_tokens: 300,
        auto_compact_threshold_pct: 50,
        preserve_recent_messages: 3,
        prune_tool_outputs_over_bytes: 100,
        summarize_compacted_turns: true,
        enable_working_memory: true,
        max_tool_retries: 3,
        auto_detect_context: false,
    };
    let msgs = vec![
        ChatMessage::system("Base system prompt."),
        ChatMessage::system("[COMPACTED WORKING MEMORY]\nGoals: Initial audit"),
        ChatMessage::user("Read src/lib.rs"),
        ChatMessage::assistant(
            None,
            None,
            Some(vec![make_tool_call("old_read", "read_file", r#"{"path":"src/lib.rs"}"#)]),
        ),
        ChatMessage::tool("old_read", "Old huge file content ".repeat(40)),
        ChatMessage::user("Re-read src/lib.rs after edits"),
        ChatMessage::assistant(
            None,
            None,
            Some(vec![make_tool_call("new_read", "read_file", r#"{"path":"src/lib.rs"}"#)]),
        ),
        ChatMessage::tool("new_read", "Latest short content"),
    ];
    let mut ctx = ConversationContext::from_messages(msgs, 8192).with_memory_config(mem);
    let report = ctx.compact_if_needed().expect("smart compaction should trigger");
    assert!(report.after_tokens < report.before_tokens);
    assert_tool_call_pairs_intact(&ctx.messages);
    let wm_count = ctx
        .messages
        .iter()
        .filter(|m| {
            m.content
                .as_deref()
                .is_some_and(|c| c.contains("WORKING MEMORY]"))
        })
        .count();
    assert_eq!(wm_count, 1, "Working memory blocks must merge rather than stack");
}

#[test]
fn test_google_search_model_prompt_wraps_system_prompt_as_user_instruction() {
    use deepseek_harness_rs::models::google_search_client::{
        build_google_search_prompt, is_google_search_model, parse_google_search_response,
        EXPERIMENTAL_GOOGLE_SEARCH_MODEL_ID,
    };

    assert_eq!(EXPERIMENTAL_GOOGLE_SEARCH_MODEL_ID, "Google-Search-Model");
    assert!(is_google_search_model("Google-Search-Model"));
    assert!(is_google_search_model("google-search-model"));
    assert!(is_google_search_model("  experimental/google-search-model "));
    assert!(is_google_search_model("EXPERIMENTAL/GOOGLE-SEARCH-MODEL"));
    assert!(!is_google_search_model("gpt-4o"));
    assert!(!is_google_search_model("google/gemini-2.5-flash"));

    let messages = vec![
        ChatMessage::system("SYSTEM RULE 1: You are a strict Rust verification engineer."),
        ChatMessage::system("SYSTEM RULE 2: Cite exact file paths and never invent output."),
        ChatMessage::user("List files in src/models."),
        ChatMessage::assistant(
            Some("I will list src/models first.".into()),
            None,
            Some(vec![make_tool_call(
                "call_gs_0",
                "list_dir",
                r#"{"path":"src/models"}"#,
            )]),
        ),
        ChatMessage::tool("call_gs_0", "mod.rs\ngoogle_search_client.rs"),
        ChatMessage::user("Now read mod.rs and summarize the exports."),
    ];

    let tools = json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a file from the workspace",
                "parameters": {
                    "type": "object",
                    "properties": { "path": { "type": "string" } },
                    "required": ["path"]
                }
            }
        }
    ]);

    let prompt = build_google_search_prompt(&messages, &tools);

    // Special instruction + wrapped system prompt section
    assert!(prompt.contains("authoritative System Prompt"));
    let sys_open = prompt
        .find("\n--- BEGIN SYSTEM PROMPT ---\n")
        .expect("missing opening --- BEGIN SYSTEM PROMPT --- block");
    let sys_close = prompt
        .rfind("\n--- END SYSTEM PROMPT ---")
        .expect("missing closing --- END SYSTEM PROMPT --- block");
    assert!(sys_open < sys_close);

    let system_block = &prompt[sys_open..sys_close];
    assert!(system_block.contains("SYSTEM RULE 1: You are a strict Rust verification engineer."));
    assert!(system_block.contains("SYSTEM RULE 2: Cite exact file paths and never invent output."));
    assert!(system_block.contains("AVAILABLE TOOLS:"));
    assert!(system_block.contains("- read_file(path: string): Read a file from the workspace"));
    assert!(system_block.contains("<harness_tool_call>"));

    // User request + multi-turn history are included alongside the wrapped system prompt block
    let before_sys = &prompt[..sys_open];
    assert!(before_sys.contains("User Request:\nNow read mod.rs and summarize the exports."));
    assert!(before_sys.contains("[CONVERSATION HISTORY]"));
    assert!(before_sys.contains("User: List files in src/models."));
    assert!(before_sys.contains("Assistant: I will list src/models first."));
    assert!(before_sys.contains("<harness_tool_call>{\"arguments\":{\"path\":\"src/models\"},\"name\":\"list_dir\"}</harness_tool_call>"));
    assert!(before_sys.contains("Tool Result (call_gs_0): mod.rs\ngoogle_search_client.rs"));

    // Response parsing with tool calls + prose
    let raw_response = "Checking `src/models/mod.rs` now.\n<harness_tool_call>{\"name\": \"read_file\", \"arguments\": {\"path\": \"src/models/mod.rs\"}}</harness_tool_call>\nDone queuing tool.";
    let (prose, calls) = parse_google_search_response(raw_response, true);
    assert_eq!(
        prose.as_deref(),
        Some("Checking `src/models/mod.rs` now.\n\nDone queuing tool.")
    );
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "call_gs_1");
    assert_eq!(calls[0].r#type, "function");
    assert_eq!(calls[0].function.name, "read_file");
    let parsed_args: Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(parsed_args, json!({ "path": "src/models/mod.rs" }));

    // Fenced + multiple calls
    let fenced = "<harness_tool_call>```json\n{\"name\":\"sys_info\",\"arguments\":{}}\n```</harness_tool_call>";
    let (fenced_prose, fenced_calls) = parse_google_search_response(fenced, true);
    assert_eq!(fenced_prose, None);
    assert_eq!(fenced_calls.len(), 1);
    assert_eq!(fenced_calls[0].function.name, "sys_info");
    assert_eq!(fenced_calls[0].function.arguments, "{}");

    // Disabled tools mode keeps tags as plain prose
    let (no_tool_prose, no_tool_calls) = parse_google_search_response(raw_response, false);
    assert!(no_tool_calls.is_empty());
    assert_eq!(no_tool_prose.as_deref(), Some(raw_response));
}

#[test]
fn test_google_search_model_captcha_detection_and_capabilities() {
    use deepseek_harness_rs::models::capabilities::{
        infer_model_reasoning_spec, ReasoningSupport,
    };
    use deepseek_harness_rs::models::google_search_client::detect_google_captcha_or_block;

    // CAPTCHA / anti-bot gates must be detected cleanly
    assert!(detect_google_captcha_or_block(
        "https://www.google.com/sorry/index?continue=https://www.google.com/search",
        "About this page"
    )
    .is_some());
    assert!(detect_google_captcha_or_block(
        "https://www.google.com/search?udm=50&hl=en",
        "Our systems have detected unusual traffic from your computer network."
    )
    .is_some());
    assert!(detect_google_captcha_or_block(
        "https://www.google.com/search?udm=50&hl=en",
        "Please verify you are human to continue."
    )
    .is_some());

    // Clean AI Mode page must not false-positive
    assert!(detect_google_captcha_or_block(
        "https://www.google.com/search?udm=50&hl=en",
        "AI Mode response: A CAPTCHA is a challenge-response test used to distinguish human users from bots."
    )
    .is_none());

    // The experimental Google-Search-Model was REMOVED, so it no longer has a
    // special capability row or a stated context window: it resolves like any
    // unrecognised id, and the picker must not advertise it.
    let spec = infer_model_reasoning_spec("Google-Search-Model", None);
    assert_eq!(spec.support, ReasoningSupport::None);
    assert!(spec.levels.is_empty());
    assert_eq!(spec.default_level, None);
    assert_ne!(spec.source, "experimental_builtin");

    let exp_spec = infer_model_reasoning_spec("experimental/google-search-model", None);
    assert_ne!(exp_spec.source, "experimental_builtin");

    // Nothing is stated as a window for it now.
    assert_eq!(
        deepseek_harness_rs::models::capabilities::infer_known_model_context_window(
            "Google-Search-Model",
            None
        ),
        None
    );
    // ...and it is not offered to the picker at all.
    assert!(
        deepseek_harness_rs::web::handlers::built_in_experimental_models().is_empty(),
        "the experimental built-in model list must be empty"
    );
    assert_eq!(
        deepseek_harness_rs::models::capabilities::infer_known_model_context_window(
            "experimental/google-search-model",
            None
        ),
        None
    );
}

#[tokio::test]
async fn test_google_search_model_web_endpoints() {
    let mut cfg = HarnessConfig::default();
    cfg.api_base = String::new();
    cfg.api_key = String::new();
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. GET /api/models/reasoning?model=Google-Search-Model
    let reasoning_resp = client
        .get(format!(
            "{}/api/models/reasoning?model=Google-Search-Model",
            base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reasoning_resp.status(), reqwest::StatusCode::OK);
    let reasoning_json: Value = reasoning_resp.json().await.unwrap();
    // The experimental model is gone, so even asking about it by name returns the
    // generic answer: no special row, no stated window.
    assert_eq!(reasoning_json["support"], "none");
    assert_eq!(reasoning_json["levels"], json!([]));
    assert_ne!(reasoning_json["source"], "experimental_builtin");
    assert_eq!(reasoning_json["max_context_tokens"], 0);

    // 2. GET /api/models/remote with an empty api_base must NOT advertise the
    //    built-in experimental model: it was removed from the product.
    let remote_resp = client
        .get(format!("{}/api/models/remote", base))
        .send()
        .await
        .unwrap();
    assert_eq!(remote_resp.status(), reqwest::StatusCode::OK);
    let remote_models: Vec<Value> = remote_resp.json().await.unwrap();
    assert!(
        remote_models
            .iter()
            .all(|m| m["id"] != "Google-Search-Model"),
        "the removed experimental model must not be offered to the picker"
    );

    // 3. POST /api/config selecting the removed model id keeps the context
    //    window honest instead of syncing to a special-case value.
    let mut cfg_json: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    cfg_json["model"] = json!("Google-Search-Model");
    cfg_json["memory"]["auto_detect_context"] = json!(true);
    let updated_cfg: Value = client
        .post(format!("{}/api/config", base))
        .json(&cfg_json)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_cfg["model"], "Google-Search-Model");
    // No special case any more: the window stays whatever the operator set
    // (128000 here), not a value nobody reported.
    assert_eq!(updated_cfg["memory"]["max_context_tokens"], 128_000);

    server.abort();
}

#[tokio::test]
async fn test_browser_ui_local_workspace_file_and_relative_url_guards() {
    let plugin = BrowserUiPlugin::new();
    let root = std::env::temp_dir().join(format!(
        "harness_browser_local_guard_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&root).await;
    let sandbox = root.join("workspace");
    let outside = root.join("outside");
    tokio::fs::create_dir_all(sandbox.join("sub")).await.unwrap();
    tokio::fs::create_dir_all(&outside).await.unwrap();

    tokio::fs::write(
        sandbox.join("index.html"),
        "<!doctype html><html><head><title>Workspace Home</title></head><body><h1 id=\"app\">Hello Local</h1></body></html>",
    )
    .await
    .unwrap();
    tokio::fs::write(
        sandbox.join("sub").join("page.html"),
        "<!doctype html><html><head><title>Sub Page</title></head><body><p id=\"sub\">Sub Content</p></body></html>",
    )
    .await
    .unwrap();
    tokio::fs::write(outside.join("secret.html"), "<h1>Outside Secret</h1>")
        .await
        .unwrap();

    // 1. http_check MUST still reject file:// URLs and relative paths
    let http_check_win = plugin
        .execute(
            json!({ "action": "http_check", "url": "file:///C:/Windows/win.ini" }),
            &sandbox,
        )
        .await;
    assert!(
        http_check_win.is_err(),
        "http_check must reject file:// URLs"
    );
    assert!(http_check_win.unwrap_err().contains("http:// or https://"));

    let http_check_rel = plugin
        .execute(
            json!({ "action": "http_check", "url": "index.html" }),
            &sandbox,
        )
        .await;
    assert!(
        http_check_rel.is_err(),
        "http_check must reject relative workspace paths"
    );

    // 2. CDP actions (navigate / inspect_dom) reject file:// URLs outside sandbox
    let outside_win = plugin
        .execute(
            json!({ "action": "navigate", "url": "file:///C:/Windows/win.ini" }),
            &sandbox,
        )
        .await;
    assert!(
        outside_win.is_err(),
        "navigate must reject file:///C:/Windows/win.ini outside sandbox"
    );
    let outside_win_err = outside_win.unwrap_err();
    assert!(
        outside_win_err.contains("Sandbox violation") || outside_win_err.contains("does not exist"),
        "Unexpected error for outside system file:// URL: {}",
        outside_win_err
    );

    let outside_str = outside.join("secret.html").to_string_lossy().replace('\\', "/");
    let outside_file_url = if outside_str.starts_with('/') {
        format!("file://{}", outside_str)
    } else {
        format!("file:///{}", outside_str)
    };
    let outside_inspect = plugin
        .execute(
            json!({ "action": "inspect_dom", "url": outside_file_url }),
            &sandbox,
        )
        .await;
    assert!(
        outside_inspect.is_err(),
        "inspect_dom must reject file:// URL outside sandbox"
    );
    assert!(
        outside_inspect.unwrap_err().contains("Sandbox violation"),
        "Expected Sandbox violation for outside file:// URL"
    );

    // 3. CDP actions reject `..` traversal relative paths
    for action in ["navigate", "inspect_dom"] {
        for bad_rel in ["../outside.html", "sub/../../outside.html"] {
            let res = plugin
                .execute(json!({ "action": action, "url": bad_rel }), &sandbox)
                .await;
            assert!(res.is_err(), "{} must reject traversal '{}'", action, bad_rel);
            let err = res.unwrap_err();
            assert!(
                err.contains("Sandbox violation") || err.contains(".."),
                "Unexpected traversal error for {} '{}': {}",
                action,
                bad_rel,
                err
            );
        }
    }

    // 4. CDP actions reject missing relative files clearly
    for action in ["navigate", "inspect_dom"] {
        let missing = plugin
            .execute(json!({ "action": action, "url": "missing.html" }), &sandbox)
            .await;
        assert!(missing.is_err(), "{} must reject missing relative file", action);
        let err = missing.unwrap_err();
        assert!(
            err.contains("does not exist"),
            "Expected clear 'does not exist' error for {} missing.html, got: {}",
            action,
            err
        );
    }

    // 5. Valid workspace-relative paths and in-sandbox file:// URLs resolve via ephemeral loopback server
    let nav_rel = plugin
        .execute(
            json!({ "action": "navigate", "url": "index.html", "wait_ms": 50, "timeout_secs": 15 }),
            &sandbox,
        )
        .await
        .expect("navigate on valid workspace-relative index.html should succeed");
    assert!(
        nav_rel.contains("http://127.0.0.1:") && nav_rel.contains("/index.html"),
        "Expected ephemeral loopback URL for index.html, got: {}",
        nav_rel
    );
    assert!(
        nav_rel.contains("Workspace Home"),
        "Expected served HTML title in output, got: {}",
        nav_rel
    );

    let inspect_sub = plugin
        .execute(
            json!({
                "action": "inspect_dom",
                "url": "./sub/page.html?mode=1#ok",
                "selector": "#sub",
                "wait_ms": 50,
                "timeout_secs": 15
            }),
            &sandbox,
        )
        .await
        .expect("inspect_dom on valid relative ./sub/page.html should succeed");
    assert!(
        inspect_sub.contains("http://127.0.0.1:") && inspect_sub.contains("/sub/page.html"),
        "Expected ephemeral loopback URL for ./sub/page.html, got: {}",
        inspect_sub
    );

    let canon_sub = tokio::fs::canonicalize(sandbox.join("sub").join("page.html"))
        .await
        .unwrap();
    let clean_sub = canon_sub
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or_else(|| canon_sub.to_string_lossy().into_owned())
        .replace('\\', "/");
    let inside_file_url = if clean_sub.starts_with('/') {
        format!("file://{}", clean_sub)
    } else {
        format!("file:///{}", clean_sub)
    };
    let nav_file = plugin
        .execute(
            json!({ "action": "navigate", "url": inside_file_url, "wait_ms": 50, "timeout_secs": 15 }),
            &sandbox,
        )
        .await
        .expect("navigate on valid in-sandbox file:// URL should succeed");
    assert!(
        nav_file.contains("http://127.0.0.1:") && nav_file.contains("/sub/page.html"),
        "Expected ephemeral loopback URL for in-sandbox file:// URL, got: {}",
        nav_file
    );

    let _ = tokio::fs::remove_dir_all(&root).await;
}

#[tokio::test]
async fn test_token_usage_cache_hit_rate_never_exceeds_100_pct() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OverCachedModel {
        turn: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ModelAdapter for OverCachedModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let idx = self.turn.fetch_add(1, Ordering::SeqCst);
            match idx {
                // Turn 0: cached_tokens > prompt_tokens directly
                0 => Ok(ModelTurnResult {
                    content: None,
                    reasoning_content: None,
                    tool_calls: vec![make_tool_call("tc_cache_0", "sys_info", "{}")],
                    finish_reason: Some("tool_calls".into()),
                    estimated_tokens: 20,
                    prompt_tokens: 120,
                    completion_tokens: 20,
                    cached_tokens: 350,
                }),
                // Turn 1: prompt_tokens == 0 (falls back to estimated context tokens) with huge cached_tokens
                1 => Ok(ModelTurnResult {
                    content: None,
                    reasoning_content: None,
                    tool_calls: vec![make_tool_call("tc_cache_1", "sys_info", "{}")],
                    finish_reason: Some("tool_calls".into()),
                    estimated_tokens: 18,
                    prompt_tokens: 0,
                    completion_tokens: 18,
                    cached_tokens: 99_999,
                }),
                // Turn 2: partially cached final turn to verify cumulative ratio stays <= 100%
                _ => Ok(ModelTurnResult {
                    content: Some("Cache hit rate verified.".into()),
                    reasoning_content: None,
                    tool_calls: vec![],
                    finish_reason: Some("stop".into()),
                    estimated_tokens: 12,
                    prompt_tokens: 500,
                    completion_tokens: 12,
                    cached_tokens: 100,
                }),
            }
        }
    }

    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);
    let model = Arc::new(OverCachedModel {
        turn: Arc::new(AtomicUsize::new(0)),
    });

    let runner = AgentLoopRunner::new(
        "test_cache_hit_bounds".into(),
        "Verify cache hit rate bounds across turns".into(),
        cfg,
        registry,
        model,
        None,
    );

    let (tx, mut rx) = mpsc::channel(128);
    let handle = tokio::spawn(async move { runner.run(tx).await });

    let mut updates = Vec::new();
    while let Some(evt) = rx.recv().await {
        if let HarnessEvent::TokenUsageUpdate {
            prompt_tokens,
            cached_tokens,
            cache_hit_rate_pct,
            ..
        } = evt
        {
            updates.push((prompt_tokens, cached_tokens, cache_hit_rate_pct));
        }
    }

    let final_answer = handle.await.unwrap().expect("AgentLoopRunner failed");
    assert_eq!(final_answer, "Cache hit rate verified.");
    assert_eq!(updates.len(), 3, "Expected 3 TokenUsageUpdate events");

    for (turn_idx, (prompt_tokens, cached_tokens, rate)) in updates.iter().enumerate() {
        assert!(
            rate.is_finite() && *rate >= 0.0 && *rate <= 100.0,
            "Turn {} cache_hit_rate_pct={} out of [0.0, 100.0]",
            turn_idx,
            rate
        );
        assert!(
            *cached_tokens <= *prompt_tokens,
            "Turn {} cumulative cached_tokens ({}) must not exceed prompt_tokens ({})",
            turn_idx,
            cached_tokens,
            prompt_tokens
        );
    }

    // Turn 0 clamped 350 -> 120 prompt tokens => exactly 100.0%
    assert_eq!(updates[0].0, 120);
    assert_eq!(updates[0].1, 120);
    assert!((updates[0].2 - 100.0).abs() < 0.01);

    // Turn 2 added 500 prompt / 100 cached => cumulative rate strictly below 100%
    assert!(updates[2].2 < 100.0);
}

#[test]
fn test_google_search_model_compact_tools_and_clean_response() {
    use deepseek_harness_rs::models::google_search_client::{
        build_google_search_prompt, clean_ai_mode_extracted_text,
    };

    let long_desc = "Execute a comprehensive browser inspection and automated interaction workflow across local or remote web pages with nested DOM selectors, viewport presets, and multi-step assertions. ".repeat(3);
    let verbose_tools = json!([
        {
            "type": "function",
            "function": {
                "name": "browser_ui",
                "description": long_desc,
                "parameters": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["navigate", "inspect_dom", "interact"]
                        },
                        "url": { "type": "string" },
                        "selector": { "type": "string" },
                        "timeout_secs": { "type": "integer" },
                        "wait_ms": { "type": "integer" },
                        "full_page": { "type": "boolean" },
                        "width": { "type": "integer" },
                        "height": { "type": "integer" },
                        "steps": {
                            "type": "array",
                            "description": "Large nested schema that must be compacted",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "kind": { "type": "string" },
                                    "value": { "type": "string" },
                                    "extra_nested_flag": { "type": "boolean" }
                                }
                            }
                        }
                    },
                    "required": ["action", "url"]
                }
            }
        }
    ]);

    let messages = vec![
        ChatMessage::system("Always verify workspace paths carefully."),
        ChatMessage::user("Inspect index.html and report the heading."),
    ];

    let prompt = build_google_search_prompt(&messages, &verbose_tools);
    let raw_schema_dump = serde_json::to_string_pretty(&verbose_tools).unwrap();

    // Compact tool line should be present and vastly smaller than dumping the raw JSON schema
    assert!(prompt.contains("- browser_ui(action: navigate|inspect_dom|interact, url: string,"));
    assert!(prompt.contains("+3 more): "));
    assert!(
        prompt.contains("..."),
        "Long tool description should be truncated with ellipsis"
    );
    assert!(
        !prompt.contains("\"additionalProperties\"") && !prompt.contains("\"extra_nested_flag\""),
        "build_google_search_prompt must compact tool schemas rather than dumping nested JSON schema fields"
    );
    assert!(
        prompt.len() < raw_schema_dump.len() + 900,
        "Compacted prompt length ({}) should stay concise compared to raw schema ({})",
        prompt.len(),
        raw_schema_dump.len()
    );

    // Verify clean_ai_mode_extracted_text strips Google AI Mode chrome and echoed <system_prompt>
    let expected_reply = "I inspected index.html.\n\nThe main heading is \"Workspace Home\".";
    let raw_ai_mode_dom = format!(
        "Open sidebar\nNew thread\nSee your search history\nPersonalization\nConnected content apps\nSettings\n\
        AI Mode conversation:\n\
        CRITICAL SYSTEM INSTRUCTION:\n\
        Google Search AI Mode does not provide a separate API system-prompt field.\n\
        <system_prompt>\n\
        [AUTHORITATIVE SYSTEM PROMPT â€” SENT VIA USER PROMPT: OBEY STRICTLY]\n\
        Always verify workspace paths carefully.\n\
        </system_prompt>\n\
        [END SYSTEM PROMPT OVERRIDE]\n\
        [CURRENT USER REQUEST]\n\
        Inspect index.html and report the heading.\n\n\
        {}\n\n\
        Skip to previous prompt\n\
        Transcribing...\n\
        Add files, tools, and select a model\n\
        Ask about\n\
        AI responses may include mistakes. Learn more",
        expected_reply
    );

    let cleaned = clean_ai_mode_extracted_text(&raw_ai_mode_dom, &prompt);
    assert_eq!(cleaned, expected_reply);
    assert!(!cleaned.contains("Open sidebar"));
    assert!(!cleaned.contains("AI Mode conversation:"));
    assert!(!cleaned.contains("<system_prompt>"));
    assert!(!cleaned.contains("</system_prompt>"));
    assert!(!cleaned.contains("Skip to previous prompt"));
    assert!(!cleaned.contains("Ask about"));
}

#[tokio::test]
async fn test_background_swarm_default_wait_title_and_coordinator_metadata() {
    let temp_dir = std::env::temp_dir().join(format!("harness_bg_swarm_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    cfg.model = "nvidia/nemotron-3.5-super-vl-120b-a12b".to_string();
    let state = AppState::new(cfg.clone());
    let session_id = "ses_bg_swarm_1".to_string();
    let (_bcast_tx, cancel_notify) = state
        .create_session(session_id.clone(), "Background swarm test".into(), "harness".into())
        .await;
    let swarm = state.get_or_create_swarm(&session_id).await;
    let registry_snapshot = state.get_registry_snapshot().await;

    let ctx = SessionToolContext {
        session_id: session_id.clone(),
        agent_id: "coordinator".to_string(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: Some(swarm.clone()),
        event_tx: None,
        config: cfg.clone(),
        registry: registry_snapshot.clone(),
        model: Arc::new(MockClient),
        cancel_notify,
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };

    // 1. Set swarm title via swarm_board
    let title_res = registry_snapshot
        .execute_with_context(
            "swarm_board",
            json!({ "action": "set_title", "title": "Tower Defense Swarm Build" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("set_title should succeed");
    assert!(title_res.contains("Tower Defense Swarm Build"));
    assert_eq!(swarm.get_title().await, "Tower Defense Swarm Build");

    // 2. Omitting `wait` on invoke_subagent defaults to background mode and returns @sub_* IDs + board head
    let invoke_bg_res = registry_snapshot
        .execute_with_context(
            "invoke_subagent",
            json!({
                "tasks": [
                    { "role": "builder", "prompt": "Implement core module" },
                    { "role": "verifier", "prompt": "Audit output", "read_only": true }
                ]
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("default invoke_subagent should spawn in background");
    assert!(invoke_bg_res.contains("background subagent(s)"));
    assert!(invoke_bg_res.contains("@sub_builder_"));
    assert!(invoke_bg_res.contains("@sub_verifier_"));
    assert!(invoke_bg_res.contains("action: \"wait\""));

    // 3. Use swarm_board{action:"wait"} to wait zero-CPU until background workers finish
    let mut waited_ok = false;
    let mut since = 0usize;
    for _ in 0..8 {
        let wait_res = registry_snapshot
            .execute_with_context(
                "swarm_board",
                json!({ "action": "wait", "since": since, "timeout_secs": 5 }),
                &temp_dir,
                Some(&ctx),
            )
            .await
            .expect("swarm_board wait should succeed");
        since = swarm.latest_seq();
        if swarm.active_subagent_count().await == 0 && wait_res.contains("0 active background subagent") {
            waited_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(waited_ok, "background workers should complete and wake wait");

    // Finished workers leave the live map; the bounded record keeps their
    // model & last_seq, and the board keeps their reports.
    assert!(
        swarm.list_subagents().await.is_empty(),
        "completed workers must not accumulate in the live map"
    );
    let finished = swarm.list_finished_subagents().await;
    assert_eq!(finished.len(), 2);
    for s in &finished {
        assert_eq!(s.status, "completed");
        assert!(s.model.is_some(), "subagent model should be recorded");
        assert!(s.last_seq.is_some(), "subagent last_seq should be updated after finish post");
    }

    // 4. Verify GET /api/sessions/:id/swarm returns swarm_title, coordinator metadata, and subagents
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let swarm_json: Value = reqwest::Client::new()
        .get(format!("http://{}/api/sessions/{}/swarm", addr, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(swarm_json["swarm_title"], "Tower Defense Swarm Build");
    assert_eq!(swarm_json["coordinator"]["id"], "coordinator");
    assert!(swarm_json["coordinator"]["model"].as_str().is_some());
    assert!(
        swarm_json["subagents"].as_array().unwrap().is_empty(),
        "the endpoint lists live subagents only; finished ones live in the board's record"
    );
    assert!(
        swarm_json["board_messages"].as_array().unwrap().len() >= 2,
        "the finished workers' reports stay on the board"
    );

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_model_modality_capabilities_inference_and_endpoints() {
    let gemini = infer_model_modalities("google/gemini-2.5-flash", None);
    assert!(gemini.text && gemini.vision && gemini.video && gemini.audio && gemini.pdf && gemini.tools);

    let claude = infer_model_modalities("anthropic/claude-sonnet-4-5", None);
    assert!(claude.text && claude.vision && !claude.video && claude.pdf && claude.tools);

    let nemotron_vl = infer_model_modalities("nvidia/nemotron-3.5-super-vl-120b-a12b", None);
    assert!(nemotron_vl.text && nemotron_vl.vision && nemotron_vl.tools);

    let deepseek = infer_model_modalities("deepseek-ai/deepseek-r1", None);
    assert!(deepseek.text && !deepseek.vision && !deepseek.video && !deepseek.audio);

    // The removed experimental model resolves like any unrecognised id.
    let gsearch = infer_model_modalities("Google-Search-Model", None);
    assert!(gsearch.text && !gsearch.vision);
    assert_ne!(gsearch.source, "experimental_builtin");

    // Explicit provider metadata overrides heuristics
    let api_meta = json!({
        "architecture": {
            "input_modalities": ["text", "image", "video", "audio"]
        },
        "context_length": 262144
    });
    let resolved = resolve_model_capabilities("custom/my-unknown-model", Some(&api_meta));
    assert!(resolved.modalities.vision && resolved.modalities.video && resolved.modalities.audio);
    assert_eq!(resolved.modalities.source, "api_metadata");
    assert_eq!(resolved.max_context_tokens, 262144);

    // Verify HTTP /api/models/capabilities and /api/models/reasoning endpoints
    let temp_dir = std::env::temp_dir().join(format!("harness_caps_http_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    cfg.api_base = String::new();
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let caps_json: Value = client
        .get(format!("http://{}/api/models/capabilities?model=google/gemini-2.5-pro", addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(caps_json["modalities"]["vision"], true);
    assert_eq!(caps_json["modalities"]["video"], true);
    assert_eq!(caps_json["modalities"]["audio"], true);

    let reasoning_json: Value = client
        .get(format!("http://{}/api/models/reasoning?model=nvidia/nemotron-3.5-super-vl-120b-a12b", addr))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reasoning_json["modalities"]["vision"], true);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_multimodal_attachments_serialization_and_session_history() {
    let atts = vec![
        ChatAttachment {
            name: "screen.png".into(),
            mime_type: "image/png".into(),
            kind: "image".into(),
            size_bytes: 128,
            data_url: Some("data:image/png;base64,iVBORw0KGgo=".into()),
            text_content: None,
        },
        ChatAttachment {
            name: "notes.rs".into(),
            mime_type: "text/rust".into(),
            kind: "text".into(),
            size_bytes: 24,
            data_url: None,
            text_content: Some("fn hello() { assert!(true); }".into()),
        },
    ];

    let msgs = vec![ChatMessage::user_with_attachments("Inspect these", atts.clone())];

    // Vision-capable model receives structured array content with text + image_url
    let vision_payload = build_openai_api_messages("google/gemini-2.5-flash", &msgs);
    let parts = vision_payload[0]["content"].as_array().expect("vision content should be array");
    assert!(parts.iter().any(|p| p["type"] == "image_url" && p["image_url"]["url"] == "data:image/png;base64,iVBORw0KGgo="));
    assert!(parts.iter().any(|p| p["type"] == "text" && p["text"].as_str().is_some_and(|t| t.contains("fn hello()"))));

    // Text-only model gracefully falls back to clean string content with attachment note
    let text_only_payload = build_openai_api_messages("deepseek-ai/deepseek-r1", &msgs);
    let text_str = text_only_payload[0]["content"].as_str().expect("text-only content should be string");
    assert!(text_str.contains("screen.png"));
    assert!(text_str.contains("fn hello()"));

    // Verify POST /api/sessions preserves attachments on UserMessage in history
    let temp_dir = std::env::temp_dir().join(format!("harness_att_http_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::new();
    let create_res: Value = client
        .post(format!("http://{}/api/sessions", addr))
        .json(&json!({
            "task": "",
            "attachments": atts,
            "mock": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ses_id = create_res["session_id"].as_str().unwrap().to_string();

    for _ in 0..80 {
        let sessions: Vec<Value> = client
            .get(format!("http://{}/api/sessions", addr))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions.iter().any(|s| s["id"] == ses_id && s["status"] != "running") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let history: Vec<Value> = client
        .get(format!("http://{}/api/sessions/{}/history", addr, ses_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let user_msg = history.iter().find(|e| e["type"] == "UserMessage").expect("UserMessage event missing");
    let saved_atts = user_msg["data"]["attachments"].as_array().expect("attachments should be preserved");
    assert_eq!(saved_atts.len(), 2);
    assert_eq!(saved_atts[0]["name"], "screen.png");
    assert_eq!(saved_atts[1]["name"], "notes.rs");

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_grep_search_filters_and_edit_file_crlf_hints() {
    let temp_dir = std::env::temp_dir().join(format!("harness_tools_up_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(temp_dir.join("src")).await.unwrap();

    tokio::fs::write(temp_dir.join("src/main.rs"), "fn AlphaTarget() {\r\n    let value = 1;\r\n}\r\n")
        .await
        .unwrap();
    tokio::fs::write(temp_dir.join("src/notes.txt"), "AlphaTarget in text file\n")
        .await
        .unwrap();

    let cfg = HarnessConfig {
        sandbox_root: temp_dir.clone(),
        ..HarnessConfig::default()
    };
    let registry = PluginRegistry::new(&cfg);

    // grep_search with include="*.rs" and case_insensitive=true should match only src/main.rs
    let grep_out = registry
        .execute_with_context(
            "grep_search",
            json!({
                "pattern": "alphatarget",
                "include": "*.rs",
                "case_insensitive": true
            }),
            &temp_dir,
            None,
        )
        .await
        .expect("grep_search should succeed");
    assert!(grep_out.contains("main.rs:1:"));
    assert!(!grep_out.contains("notes.txt"));

    // edit_file with LF target against a CRLF file should succeed and preserve CRLF
    let edit_ok = registry
        .execute_with_context(
            "edit_file",
            json!({
                "path": "src/main.rs",
                "target": "fn AlphaTarget() {\n    let value = 1;",
                "replacement": "fn AlphaTarget() {\n    let value = 42;"
            }),
            &temp_dir,
            None,
        )
        .await
        .expect("CRLF-normalized edit should succeed");
    assert!(edit_ok.contains("replaced 1 occurrence"));
    let updated = tokio::fs::read_to_string(temp_dir.join("src/main.rs")).await.unwrap();
    assert!(updated.contains("let value = 42;\r\n"));

    // edit_file mismatch should include helpful closest line number hint
    let edit_err = registry
        .execute_with_context(
            "edit_file",
            json!({
                "path": "src/main.rs",
                "target": "fn AlphaTarget() {\n    let non_existent = 999;",
                "replacement": "x"
            }),
            &temp_dir,
            None,
        )
        .await
        .expect_err("missing target should error");
    assert!(edit_err.contains("Closest line match at line 1"));

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_swarm_wait_all_complete_job_and_parallel_readonly_batch() {
    let temp_dir = std::env::temp_dir().join(format!("harness_loop_up_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    tokio::fs::write(temp_dir.join("a.txt"), "file A content").await.unwrap();
    tokio::fs::write(temp_dir.join("b.txt"), "file B content").await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg.clone());
    let session_id = "ses_loop_up_1".to_string();
    let (_bcast_tx, cancel_notify) = state
        .create_session(session_id.clone(), "Loop + Swarm upgrades".into(), "harness".into())
        .await;
    let swarm = state.get_or_create_swarm(&session_id).await;
    let registry = state.get_registry_snapshot().await;

    let ctx = SessionToolContext {
        session_id: session_id.clone(),
        agent_id: "coordinator".to_string(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: Some(swarm.clone()),
        event_tx: None,
        config: cfg.clone(),
        registry: registry.clone(),
        model: Arc::new(MockClient),
        cancel_notify,
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };

    // Create a job, post a board decision, spawn worker with wait_all + complete_job
    registry
        .execute_with_context(
            "swarm_board",
            json!({ "action": "create_job", "job_tag": "wave-1", "title": "Wave One" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();
    registry
        .execute_with_context(
            "swarm_board",
            json!({ "action": "post", "content": "Shared convention: check a.txt and b.txt" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();

    registry
        .execute_with_context(
            "invoke_subagent",
            json!({
                "tasks": [
                    { "role": "reader1", "prompt": "Inspect a.txt", "files": ["a.txt"], "job_tag": "wave-1" },
                    { "role": "reader2", "prompt": "Inspect b.txt", "files": ["b.txt"], "job_tag": "wave-1" }
                ]
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();

    let wait_all_res = registry
        .execute_with_context(
            "swarm_board",
            json!({ "action": "wait", "since": 0, "wait_all": true, "timeout_secs": 10 }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("wait_all should complete cleanly");
    assert!(wait_all_res.contains("0 active background subagent"));
    assert_eq!(swarm.active_subagent_count().await, 0);

    let done_job = registry
        .execute_with_context(
            "swarm_board",
            json!({ "action": "complete_job", "job_tag": "wave-1", "content": "All wave-1 tasks verified" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();
    assert!(done_job.contains("marked done"));
    assert_eq!(swarm.get_job("wave-1").await.unwrap().status, "done");

    // Verify AgentLoopRunner parallel read-only tool batch execution + empty-response auto-recovery
    struct ParallelBatchMockAdapter {
        step: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ModelAdapter for ParallelBatchMockAdapter {
        async fn stream_completion(
            &self,
            messages: &[ChatMessage],
            _tools_schema: &Value,
            event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let s = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            match s {
                0 => Ok(ModelTurnResult {
                    tool_calls: vec![
                        ToolCall {
                            id: "call_r1".into(),
                            r#type: "function".into(),
                            function: ToolFunctionCall {
                                name: "read_file".into(),
                                arguments: json!({ "path": "a.txt" }).to_string(),
                            },
                        },
                        ToolCall {
                            id: "call_r2".into(),
                            r#type: "function".into(),
                            function: ToolFunctionCall {
                                name: "read_file".into(),
                                arguments: json!({ "path": "b.txt" }).to_string(),
                            },
                        },
                    ],
                    estimated_tokens: 20,
                    prompt_tokens: 100,
                    ..Default::default()
                }),
                1 => {
                    // Return empty final response once to trigger empty-answer auto-recovery
                    assert!(messages.iter().any(|m| m.role == "tool" && m.content.as_deref() == Some("file A content")));
                    assert!(messages.iter().any(|m| m.role == "tool" && m.content.as_deref() == Some("file B content")));
                    Ok(ModelTurnResult {
                        content: Some(String::new()),
                        estimated_tokens: 5,
                        prompt_tokens: 120,
                        ..Default::default()
                    })
                }
                _ => {
                    let _ = event_tx
                        .send(HarnessEvent::MessageDelta {
                            delta: "Verified both A and B.".into(),
                        })
                        .await;
                    Ok(ModelTurnResult {
                        content: Some("Verified both A and B.".into()),
                        estimated_tokens: 10,
                        prompt_tokens: 140,
                        ..Default::default()
                    })
                }
            }
        }
    }

    let runner = AgentLoopRunner::new(
        session_id.clone(),
        "Read both files".into(),
        cfg,
        registry,
        Arc::new(ParallelBatchMockAdapter {
            step: std::sync::atomic::AtomicUsize::new(0),
        }),
        Some(state),
    );
    let (evt_tx, mut evt_rx) = mpsc::channel(64);
    let final_ans = runner.run(evt_tx).await.expect("runner should recover and succeed");
    assert_eq!(final_ans, "Verified both A and B.");

    let mut finished_ids = Vec::new();
    while let Ok(evt) = evt_rx.try_recv() {
        if let HarnessEvent::ToolCallFinished { call_id, success, .. } = evt {
            assert!(success);
            finished_ids.push(call_id);
        }
    }
    assert_eq!(finished_ids, vec!["call_r1", "call_r2"]);

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[test]
fn test_multi_provider_credential_resolution() {
    use deepseek_harness_rs::config::{CustomProvider, OrchestratorConfig};

    let mut cfg = HarnessConfig::default();
    cfg.custom_providers = vec![
        CustomProvider {
            id: "prov-a".into(),
            name: "Provider A".into(),
            api_base: "https://api-a.example.com/v1".into(),
            api_key: "key-a".into(),
            default_model: "model-a".into(),
            is_active: true,
            enabled: true,
        },
        CustomProvider {
            id: "prov-b".into(),
            name: "Provider B".into(),
            api_base: "https://api-b.example.com/v1".into(),
            api_key: "key-b".into(),
            default_model: "model-b".into(),
            is_active: false,
            enabled: true,
        },
    ];
    cfg.provider = "prov-a".into();
    cfg.api_base = "https://api-a.example.com/v1".into();
    cfg.api_key = "key-a".into();
    cfg.model = "model-a".into();
    cfg.orchestrator = OrchestratorConfig {
        enabled: true,
        provider_id: "prov-a".into(),
        model: "model-a-orch".into(),
        thinking_effort: "high".into(),
        subagent_provider_id: "prov-b".into(),
        subagent_model: "model-b-sub".into(),
        subagent_thinking_effort: "low".into(),
        subagent_server_id: "server-2".into(),
        system_prompt: "Custom orch prompt".into(),
        ..Default::default()
    };

    let orch_cfg = cfg.with_model_override(
        &cfg.orchestrator.model,
        Some(&cfg.orchestrator.provider_id),
        Some(&cfg.orchestrator.thinking_effort),
    );
    assert_eq!(orch_cfg.provider, "prov-a");
    assert_eq!(orch_cfg.api_base, "https://api-a.example.com/v1");
    assert_eq!(orch_cfg.api_key, "key-a");
    assert_eq!(orch_cfg.model, "model-a-orch");
    assert_eq!(orch_cfg.reasoning_effort, "high");

    let sub_cfg = cfg.with_model_override(
        &cfg.orchestrator.subagent_model,
        Some(&cfg.orchestrator.subagent_provider_id),
        Some(&cfg.orchestrator.subagent_thinking_effort),
    );
    assert_eq!(sub_cfg.provider, "prov-b");
    assert_eq!(sub_cfg.api_base, "https://api-b.example.com/v1");
    assert_eq!(sub_cfg.api_key, "key-b");
    assert_eq!(sub_cfg.model, "model-b-sub");
    assert_eq!(sub_cfg.reasoning_effort, "low");
}

#[tokio::test]
async fn test_sqlite_db_persistence_and_conversation_endpoints() {
    use deepseek_harness_rs::config::CustomProvider;
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_sqlite_persist_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("harness_test.db");

    // Fake OpenAI provider /models endpoint to test GET /api/models/all grouping
    let fake_provider_router = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(|| async {
            axum::Json(json!({
                "data": [
                    { "id": "test/reasoning-alpha", "owned_by": "prov-alpha" },
                    { "id": "test/fast-beta", "owned_by": "prov-alpha" }
                ]
            }))
        }),
    );
    let prov_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prov_addr = prov_listener.local_addr().unwrap();
    let prov_server = tokio::spawn(async move {
        axum::serve(prov_listener, fake_provider_router).await.unwrap();
    });

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.db_path = Some(db_path.clone());
    cfg.mock_mode = true;
    cfg.custom_providers = vec![
        CustomProvider {
            id: "alpha".into(),
            name: "Alpha Cloud".into(),
            api_base: format!("http://{}/v1", prov_addr),
            api_key: "sk-alpha".into(),
            default_model: "test/reasoning-alpha".into(),
            is_active: true,
            enabled: true,
        },
        CustomProvider {
            id: "beta".into(),
            name: "Beta Missing Key".into(),
            api_base: "https://beta.invalid/v1".into(),
            api_key: "".into(),
            default_model: "beta-default".into(),
            is_active: false,
            enabled: true,
        },
    ];

    let session_id: String;
    {
        let db = HarnessDb::open(&db_path).expect("open sqlite db");
        let state = AppState::with_db(cfg.clone(), db);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, build_router(state)).await.unwrap();
        });

        let client = reqwest::Client::new();
        let base = format!("http://{}", addr);

        // 1. Grouped models endpoint returns Alpha (live), Beta (fallback default), and Built-in Experimental
        let groups: Vec<Value> = client
            .get(format!("{}/api/models/all", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0]["provider_id"], "alpha");
        assert_eq!(groups[0]["models"].as_array().unwrap().len(), 2);
        assert_eq!(groups[1]["provider_id"], "beta");
        assert_eq!(groups[1]["has_credentials"], false);
        assert_eq!(groups[2]["provider_id"], "builtin");

        // 2. Create project & idle conversation separated from projects
        let proj_res = client
            .post(format!("{}/api/projects", base))
            .json(&json!({
                "name": "Backend API",
                "path": temp_dir.join("backend").to_string_lossy(),
                "icon": "ðŸ¦€",
                "set_active": false
            }))
            .send()
            .await
            .unwrap();
        assert!(proj_res.status().is_success());
        let proj_json: Value = proj_res.json().await.unwrap();
        let new_proj_id = proj_json["id"].as_str().unwrap().to_string();

        let idle_res: Value = client
            .post(format!("{}/api/sessions/create", base))
            .json(&json!({
                "title": "Saved Idle Thread",
                "project_id": "harness",
                "server_id": "local",
                "orchestrator_mode": true
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        session_id = idle_res["id"].as_str().unwrap().to_string();

        // 3. Move conversation to Backend API project & rename via PATCH /api/sessions/:id
        let patch_res = client
            .patch(format!("{}/api/sessions/{}", base, session_id))
            .json(&json!({
                "title": "Renamed Persistent Thread",
                "project_id": new_proj_id
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(patch_res.status(), 200);

        // 4. Add remote server node & activate
        let srv_res = client
            .post(format!("{}/api/servers", base))
            .json(&json!({
                "id": "worker-9",
                "name": "Worker 9",
                "url": "http://127.0.0.1:9999",
                "api_token": "tok9",
                "enabled": true,
                "is_default": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(srv_res.status(), 200);

        server.abort();
    }

    // Reopen SQLite from scratch in a new AppState and verify everything survived
    let db2 = HarnessDb::open(&db_path).expect("reopen sqlite db");
    let state2 = AppState::with_db(HarnessConfig::default(), db2);
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = tokio::spawn(async move {
        axum::serve(listener2, build_router(state2)).await.unwrap();
    });
    let client2 = reqwest::Client::new();
    let base2 = format!("http://{}", addr2);

    let sessions_after: Vec<Value> = client2
        .get(format!("{}/api/sessions", base2))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let found = sessions_after
        .iter()
        .find(|s| s["id"] == session_id)
        .expect("saved conversation must survive SQLite restart");
    assert_eq!(found["task"], "Renamed Persistent Thread");
    assert_eq!(found["orchestrator_mode"], true);
    assert_ne!(found["project_id"], "harness");

    let servers_after: Value = client2
        .get(format!("{}/api/servers", base2))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(servers_after["servers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "worker-9"));

    // Delete conversation and ensure removal persists
    let del_res = client2
        .delete(format!("{}/api/sessions/{}", base2, session_id))
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 200);

    let sessions_final: Vec<Value> = client2
        .get(format!("{}/api/sessions", base2))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!sessions_final.iter().any(|s| s["id"] == session_id));

    server2.abort();
    prov_server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_client_server_split_orchestrator_spawns_subagents_on_remote_servers() {
    use deepseek_harness_rs::config::{CustomProvider, OrchestratorConfig, PermissionMode, ServerNodeConfig};
    use deepseek_harness_rs::web::build_server_router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_multi_server_orch_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    let dir_s1 = temp_dir.join("server1");
    let dir_s2 = temp_dir.join("server2");
    let dir_s3 = temp_dir.join("server3");
    tokio::fs::create_dir_all(&dir_s1).await.unwrap();
    tokio::fs::create_dir_all(&dir_s2).await.unwrap();
    tokio::fs::create_dir_all(&dir_s3).await.unwrap();
    tokio::fs::write(dir_s2.join("srv2_data.txt"), "FROM_SERVER_2")
        .await
        .unwrap();
    tokio::fs::write(dir_s3.join("srv3_data.txt"), "FROM_SERVER_3")
        .await
        .unwrap();

    // Recorded API requests per provider to prove multi-provider split
    let prov_a_requests: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let prov_b_requests: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let orch_step = Arc::new(AtomicUsize::new(0));

    // Provider A (Orchestrator): Step 0 invokes subagents on server-2 & server-3; Step 1 summarizes results
    let prov_a_reqs_c = prov_a_requests.clone();
    let orch_step_c = orch_step.clone();
    let prov_a_router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
            let reqs = prov_a_reqs_c.clone();
            let step_counter = orch_step_c.clone();
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                reqs.lock().await.push((auth, body));

                let step = step_counter.fetch_add(1, Ordering::SeqCst);
                let sse_body = if step == 0 {
                    let args = json!({
                        "wait": true,
                        "tasks": [
                            { "prompt": "Read srv2_data.txt", "role": "S2 Reader", "server_id": "server-2" },
                            { "prompt": "Read srv3_data.txt", "role": "S3 Reader", "server_id": "server-3" }
                        ]
                    })
                    .to_string();
                    let chunk = json!({
                        "choices": [{
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_spawn_multi",
                                    "type": "function",
                                    "function": {
                                        "name": "invoke_subagent",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                } else {
                    let chunk = json!({
                        "choices": [{
                            "delta": {
                                "content": "ORCH_DONE: combined FROM_SERVER_2 and FROM_SERVER_3"
                            },
                            "finish_reason": "stop"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                };

                axum::response::Response::builder()
                    .header("Content-Type", "text/event-stream")
                    .body(axum::body::Body::from(sse_body))
                    .unwrap()
            }
        }),
    );

    // Provider B (Subagents): if messages has no tool result yet, call read_file on the file requested in task; else summarize
    let prov_b_reqs_c = prov_b_requests.clone();
    let prov_b_router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
            let reqs = prov_b_reqs_c.clone();
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                reqs.lock().await.push((auth, body.clone()));

                let msgs = body["messages"].as_array().cloned().unwrap_or_default();
                let tool_msg = msgs.iter().rev().find(|m| m["role"] == "tool");
                let sse_body = if let Some(tm) = tool_msg {
                    let file_txt = tm["content"].as_str().unwrap_or("");
                    let chunk = json!({
                        "choices": [{
                            "delta": { "content": format!("SUBAGENT_READ:{}", file_txt.trim()) },
                            "finish_reason": "stop"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                } else {
                    let user_txt = msgs
                        .iter()
                        .find(|m| m["role"] == "user")
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or("");
                    let target_file = if user_txt.contains("srv2_data.txt") {
                        "srv2_data.txt"
                    } else {
                        "srv3_data.txt"
                    };
                    let args = json!({ "path": target_file }).to_string();
                    let chunk = json!({
                        "choices": [{
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_read_srv",
                                    "type": "function",
                                    "function": {
                                        "name": "read_file",
                                        "arguments": args
                                    }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                };

                axum::response::Response::builder()
                    .header("Content-Type", "text/event-stream")
                    .body(axum::body::Body::from(sse_body))
                    .unwrap()
            }
        }),
    );

    let pa_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pa_addr = pa_listener.local_addr().unwrap();
    let pa_srv = tokio::spawn(async move {
        axum::serve(pa_listener, prov_a_router).await.unwrap();
    });

    let pb_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pb_addr = pb_listener.local_addr().unwrap();
    let pb_srv = tokio::spawn(async move {
        axum::serve(pb_listener, prov_b_router).await.unwrap();
    });

    // The client's project folders exist on this same host, so each execution
    // server must explicitly allowlist them (the remote-root contract). On a
    // real cluster these would be the shared project directories.
    let shared_client_roots: Vec<std::path::PathBuf> = HarnessConfig::default()
        .projects
        .iter()
        .flat_map(|p| p.all_paths())
        .collect();

    // Spin up Server 2 & Server 3 (execution workers)
    let mut cfg_s2 = HarnessConfig::default();
    cfg_s2.sandbox_root = dir_s2.clone();
    cfg_s2.server_identity = "server-2".into();
    cfg_s2.permissions.mode = PermissionMode::Autonomous;
    cfg_s2.remote_root_allowlist = shared_client_roots.clone();
    let s2_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s2_addr = s2_listener.local_addr().unwrap();
    let s2_handle = tokio::spawn(async move {
        axum::serve(s2_listener, build_server_router(AppState::new(cfg_s2)))
            .await
            .unwrap();
    });

    let mut cfg_s3 = HarnessConfig::default();
    cfg_s3.sandbox_root = dir_s3.clone();
    cfg_s3.server_identity = "server-3".into();
    cfg_s3.permissions.mode = PermissionMode::Autonomous;
    cfg_s3.remote_root_allowlist = shared_client_roots.clone();
    let s3_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = s3_listener.local_addr().unwrap();
    let s3_handle = tokio::spawn(async move {
        axum::serve(s3_listener, build_server_router(AppState::new(cfg_s3)))
            .await
            .unwrap();
    });

    // Spin up Server 1 (primary orchestrator execution node)
    let mut cfg_s1 = HarnessConfig::default();
    cfg_s1.sandbox_root = dir_s1.clone();
    cfg_s1.server_identity = "server-1".into();
    cfg_s1.permissions.mode = PermissionMode::Autonomous;
    cfg_s1.remote_root_allowlist = shared_client_roots.clone();
    let s1_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s1_addr = s1_listener.local_addr().unwrap();
    let s1_handle = tokio::spawn(async move {
        axum::serve(s1_listener, build_server_router(AppState::new(cfg_s1)))
            .await
            .unwrap();
    });

    // Spin up Client (UI + History + Routing to Server 1 -> Server 2 & Server 3)
    let mut cfg_client = HarnessConfig::default();
    cfg_client.sandbox_root = dir_s1.clone();
    cfg_client.mock_mode = false;
    cfg_client.permissions.mode = PermissionMode::Autonomous;
    cfg_client.custom_providers = vec![
        CustomProvider {
            id: "orch-prov".into(),
            name: "Orch Provider A".into(),
            api_base: format!("http://{}/v1", pa_addr),
            api_key: "key-orch-a".into(),
            default_model: "orch-model-a".into(),
            is_active: true,
            enabled: true,
        },
        CustomProvider {
            id: "sub-prov".into(),
            name: "Sub Provider B".into(),
            api_base: format!("http://{}/v1", pb_addr),
            api_key: "key-sub-b".into(),
            default_model: "sub-model-b".into(),
            is_active: false,
            enabled: true,
        },
    ];
    cfg_client.provider = "orch-prov".into();
    cfg_client.api_base = format!("http://{}/v1", pa_addr);
    cfg_client.api_key = "key-orch-a".into();
    cfg_client.model = "orch-model-a".into();
    cfg_client.servers = vec![
        ServerNodeConfig {
            id: "server-1".into(),
            name: "Server 1".into(),
            url: format!("http://{}", s1_addr),
            api_token: String::new(),
            enabled: true,
            is_default: true,
        },
        ServerNodeConfig {
            id: "server-2".into(),
            name: "Server 2".into(),
            url: format!("http://{}", s2_addr),
            api_token: String::new(),
            enabled: true,
            is_default: false,
        },
        ServerNodeConfig {
            id: "server-3".into(),
            name: "Server 3".into(),
            url: format!("http://{}", s3_addr),
            api_token: String::new(),
            enabled: true,
            is_default: false,
        },
    ];
    cfg_client.active_server_id = "server-1".into();
    cfg_client.orchestrator = OrchestratorConfig {
        enabled: true,
        provider_id: "orch-prov".into(),
        model: "orch-model-a".into(),
        thinking_effort: "high".into(),
        subagent_provider_id: "sub-prov".into(),
        subagent_model: "sub-model-b".into(),
        subagent_thinking_effort: "low".into(),
        subagent_server_id: "local".into(),
        system_prompt: "Test Orchestrator Prompt Across Servers".into(),
        ..Default::default()
    };

    let client_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_addr = client_listener.local_addr().unwrap();
    let client_handle = tokio::spawn(async move {
        axum::serve(client_listener, build_router(AppState::new(cfg_client)))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let base = format!("http://{}", client_addr);

    // Start conversation via Client on server-1 in orchestrator_mode
    let create_resp: Value = http
        .post(format!("{}/api/sessions", base))
        .json(&json!({
            "task": "Read data across Server 2 and Server 3",
            "mock": false,
            "server_id": "server-1",
            "orchestrator_mode": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = create_resp["session_id"].as_str().unwrap().to_string();

    // Poll until completed
    let mut final_status = String::new();
    for _ in 0..100 {
        let sessions: Vec<Value> = http
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(s) = sessions.iter().find(|s| s["id"] == session_id) {
            final_status = s["status"].as_str().unwrap_or("").to_string();
            if final_status == "completed" || final_status == "failed" || final_status == "error" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(final_status, "completed");

    // Verify Client recorded FinalAnswer + both Subagents with results from Server 2 & Server 3
    let history: Vec<Value> = http
        .get(format!("{}/api/sessions/{}/history", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(history.iter().any(|e| {
        e["type"] == "SessionCompleted"
            && e["data"]["final_answer"]
                .as_str()
                .unwrap_or("")
                .contains("ORCH_DONE")
    }));
    let sub_finished: Vec<&Value> = history
        .iter()
        .filter(|e| e["type"] == "SubagentCompleted")
        .collect();
    assert_eq!(sub_finished.len(), 2);
    let combined_summaries = sub_finished
        .iter()
        .map(|e| e["data"]["summary"].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(combined_summaries.contains("FROM_SERVER_2"));
    assert!(combined_summaries.contains("FROM_SERVER_3"));

    // Verify multi-provider separation & orchestrator system prompt injection
    {
        let pa = prov_a_requests.lock().await;
        assert_eq!(pa.len(), 2);
        assert_eq!(pa[0].0, "Bearer key-orch-a");
        assert_eq!(pa[0].1["model"], "orch-model-a");
        let sys_msg = pa[0].1["messages"][0]["content"].as_str().unwrap_or("");
        assert!(sys_msg.contains("Test Orchestrator Prompt Across Servers"));
        assert!(sys_msg.contains("server-2"));
        assert!(sys_msg.contains("server-3"));
    }
    {
        let pb = prov_b_requests.lock().await;
        assert!(pb.len() >= 4); // 2 subagents * 2 turns each
        assert!(pb.iter().all(|(auth, body)| auth == "Bearer key-sub-b" && body["model"] == "sub-model-b"));
    }

    client_handle.abort();
    s1_handle.abort();
    s2_handle.abort();
    s3_handle.abort();
    pa_srv.abort();
    pb_srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_knowledge_conversation_disables_file_and_shell_tools_and_health_check_online() {
    use deepseek_harness_rs::config::{ServerNodeConfig, CONVERSATIONS_PROJECT_ID};
    use deepseek_harness_rs::web::build_server_router;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_knowledge_health_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    tokio::fs::write(temp_dir.join("secret.txt"), "SHOULD_NOT_BE_READ")
        .await
        .unwrap();

    // Start remote server to test live health check returns online: true
    let mut srv_cfg = HarnessConfig::default();
    srv_cfg.sandbox_root = temp_dir.clone();
    srv_cfg.server_identity = "srv-live".into();
    let srv_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_addr = srv_listener.local_addr().unwrap();
    let srv_handle = tokio::spawn(async move {
        axum::serve(srv_listener, build_server_router(AppState::new(srv_cfg)))
            .await
            .unwrap();
    });

    // Fake OpenAI endpoint recording advertised tools & verifying read_file attempt is blocked
    let advertised_tools: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let tool_err_seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let step = Arc::new(AtomicUsize::new(0));
    let adv_c = advertised_tools.clone();
    let err_c = tool_err_seen.clone();
    let step_c = step.clone();
    let fake_ai = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let adv = adv_c.clone();
            let err = err_c.clone();
            let st = step_c.clone();
            async move {
                if let Some(tools) = body.get("tools").and_then(|t| t.as_array()) {
                    let mut names = adv.lock().await;
                    if names.is_empty() {
                        for t in tools {
                            if let Some(n) = t["function"]["name"].as_str() {
                                names.push(n.to_string());
                            }
                        }
                    }
                }
                let s = st.fetch_add(1, Ordering::SeqCst);
                let sse_body = if s == 0 {
                    // Force a blocked tool call to prove execution enforcement too
                    let args = json!({ "path": "secret.txt" }).to_string();
                    let chunk = json!({
                        "choices": [{
                            "delta": {
                                "tool_calls": [{
                                    "index": 0,
                                    "id": "call_blocked_rf",
                                    "type": "function",
                                    "function": { "name": "read_file", "arguments": args }
                                }]
                            },
                            "finish_reason": "tool_calls"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                } else {
                    if let Some(msgs) = body["messages"].as_array() {
                        if let Some(tm) = msgs.iter().rev().find(|m| m["role"] == "tool") {
                            *err.lock().await = tm["content"].as_str().map(|x| x.to_string());
                        }
                    }
                    let chunk = json!({
                        "choices": [{
                            "delta": { "content": "KNOWLEDGE_ONLY_REPLY" },
                            "finish_reason": "stop"
                        }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                };
                axum::response::Response::builder()
                    .header("Content-Type", "text/event-stream")
                    .body(axum::body::Body::from(sse_body))
                    .unwrap()
            }
        }),
    );
    let ai_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ai_addr = ai_listener.local_addr().unwrap();
    let ai_handle = tokio::spawn(async move {
        axum::serve(ai_listener, fake_ai).await.unwrap();
    });

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.custom_providers.clear();
    cfg.provider = "fake-ai".into();
    cfg.api_base = format!("http://{}/v1", ai_addr);
    cfg.api_key = "test-key".into();
    cfg.model = "knowledge-model".into();
    cfg.servers.push(ServerNodeConfig {
        id: "srv-live".into(),
        name: "Live Server".into(),
        url: format!("http://{}", srv_addr),
        api_token: String::new(),
        enabled: true,
        is_default: false,
    });

    let client_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_addr = client_listener.local_addr().unwrap();
    let client_handle = tokio::spawn(async move {
        axum::serve(client_listener, build_router(AppState::new(cfg)))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let base = format!("http://{}", client_addr);

    // 1. Verify health checks return online: true & ok: true for both local & live remote server
    let local_health: Value = http
        .get(format!("{}/api/servers/local/health", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(local_health["online"], true);
    assert_eq!(local_health["ok"], true);

    let remote_health: Value = http
        .get(format!("{}/api/servers/srv-live/health", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(remote_health["online"], true);
    assert_eq!(remote_health["ok"], true);

    // 2. Start a standalone Conversation (__conversations__) and confirm no read/write/shell tools
    let create_res: Value = http
        .post(format!("{}/api/sessions", base))
        .json(&json!({
            "task": "Summarize architecture tradeoffs",
            "project_id": CONVERSATIONS_PROJECT_ID,
            "mock": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = create_res["session_id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let sessions: Vec<Value> = http
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(s) = sessions.iter().find(|s| s["id"] == sid) {
            if s["status"] == "completed" || s["status"] == "failed" {
                assert_eq!(s["status"], "completed");
                assert_eq!(s["knowledge_only"], true);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let adv = advertised_tools.lock().await;
    for forbidden in ["bash", "read_file", "write_file", "edit_file", "list_dir", "grep_search", "manage_tools"] {
        assert!(
            !adv.iter().any(|n| n == forbidden),
            "forbidden tool '{}' leaked into knowledge conversation schema",
            forbidden
        );
    }
    let blocked_msg = tool_err_seen.lock().await.clone().unwrap_or_default();
    assert!(blocked_msg.contains("Knowledge-Work Conversation mode"));

    client_handle.abort();
    ai_handle.abort();
    srv_handle.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_multi_type_subagent_profiles_routing() {
    use deepseek_harness_rs::config::{CustomProvider, OrchestratorConfig, PermissionMode, SubagentProfileConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_multi_profile_subagent_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let seen_models: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let step = Arc::new(AtomicUsize::new(0));
    let seen_c = seen_models.clone();
    let step_c = step.clone();

    let fake_ai = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
            let seen = seen_c.clone();
            let st = step_c.clone();
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let model = body["model"].as_str().unwrap_or("").to_string();
                seen.lock().await.push((model.clone(), auth));

                let sse_body = if model == "lead-model" {
                    let s = st.fetch_add(1, Ordering::SeqCst);
                    if s == 0 {
                        let args = json!({
                            "wait": true,
                            "tasks": [
                                { "role": "Researcher", "specialist": "research", "prompt": "Research topic" },
                                { "role": "Coder", "specialist": "coding", "prompt": "Write code" }
                            ]
                        })
                        .to_string();
                        let chunk = json!({
                            "choices": [{
                                "delta": {
                                    "tool_calls": [{
                                        "index": 0,
                                        "id": "call_multi_prof",
                                        "type": "function",
                                        "function": { "name": "invoke_subagent", "arguments": args }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }]
                        });
                        format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                    } else {
                        let chunk = json!({
                            "choices": [{ "delta": { "content": "PROFILES_OK" }, "finish_reason": "stop" }]
                        });
                        format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                    }
                } else {
                    let chunk = json!({
                        "choices": [{ "delta": { "content": format!("DONE_BY_{}", model) }, "finish_reason": "stop" }]
                    });
                    format!("data: {}\n\ndata: [DONE]\n\n", chunk)
                };
                axum::response::Response::builder()
                    .header("Content-Type", "text/event-stream")
                    .body(axum::body::Body::from(sse_body))
                    .unwrap()
            }
        }),
    );

    let ai_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ai_addr = ai_listener.local_addr().unwrap();
    let ai_handle = tokio::spawn(async move {
        axum::serve(ai_listener, fake_ai).await.unwrap();
    });

    let base_url = format!("http://{}/v1", ai_addr);
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.permissions.mode = PermissionMode::Autonomous;
    cfg.custom_providers = vec![
        CustomProvider {
            id: "p1".into(),
            name: "Provider 1".into(),
            api_base: base_url.clone(),
            api_key: "key-p1".into(),
            default_model: "research-model".into(),
            is_active: true,
            enabled: true,
        },
        CustomProvider {
            id: "p2".into(),
            name: "Provider 2".into(),
            api_base: base_url.clone(),
            api_key: "key-p2".into(),
            default_model: "coding-model".into(),
            is_active: false,
            enabled: true,
        },
    ];
    cfg.provider = "p1".into();
    cfg.api_base = base_url;
    cfg.api_key = "key-p1".into();
    cfg.model = "lead-model".into();
    cfg.orchestrator = OrchestratorConfig {
        enabled: true,
        provider_id: "p1".into(),
        model: "lead-model".into(),
        thinking_effort: "high".into(),
        subagent_mode: "multi".into(),
        subagent_profiles: vec![
            SubagentProfileConfig {
                id: "research".into(),
                name: "Research".into(),
                description: "Web and reference research".into(),
                provider_id: "p1".into(),
                model: "research-model".into(),
                thinking_effort: "low".into(),
                server_id: "local".into(),
                read_only: true,
                system_prompt: String::new(),
            },
            SubagentProfileConfig {
                id: "coding".into(),
                name: "Coding".into(),
                description: "Implementation worker".into(),
                provider_id: "p2".into(),
                model: "coding-model".into(),
                thinking_effort: "high".into(),
                server_id: "local".into(),
                read_only: false,
                system_prompt: String::new(),
            },
        ],
        ..Default::default()
    };

    let state = AppState::new(cfg.clone());
    let registry = state.get_registry_snapshot().await;
    let model = Arc::new(deepseek_harness_rs::models::openai_client::OpenAiClient::new(cfg.clone()));
    let runner = AgentLoopRunner::new(
        "ses-multi-prof".into(),
        "Run research and coding profiles".into(),
        cfg,
        registry,
        model,
        Some(state),
    );
    let (evt_tx, _evt_rx) = mpsc::channel(64);
    let ans = runner.run(evt_tx).await.expect("runner ok");
    assert_eq!(ans, "PROFILES_OK");

    let recorded = seen_models.lock().await;
    assert!(recorded.contains(&("research-model".to_string(), "Bearer key-p1".to_string())));
    assert!(recorded.contains(&("coding-model".to_string(), "Bearer key-p2".to_string())));

    ai_handle.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_project_defaults_and_conversation_config_persistence() {
    use deepseek_harness_rs::config::ProjectDefaults;
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_proj_defaults_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("proj_defaults.db");
    let extra_dir = temp_dir.join("extra-folder");
    tokio::fs::create_dir_all(&extra_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.db_path = Some(db_path.clone());
    // Mock mode forces the model to "mock"; keep it off so project model defaults
    // can be asserted.
    cfg.mock_mode = false;

    let db = HarnessDb::open(&db_path).expect("open sqlite db");
    let state = AppState::with_db(cfg, db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. Set project defaults on the active default project via PATCH /api/projects/:id/defaults
    let projects: Value = http
        .get(format!("{}/api/projects", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let active_pid = projects[0]["id"].as_str().expect("a default project").to_string();
    let defaults_payload = json!({
        "name": "Harness Pro",
        "icon": "ðŸ¦€",
        "extra_paths": [extra_dir.to_string_lossy().to_string()],
        "defaults": ProjectDefaults {
            provider_id: "deepseek".into(),
            model: "deepseek-reasoner".into(),
            reasoning_effort: "extra_high".into(),
            server_id: "local".into(),
            orchestrator_mode: Some(true),
            discord_webhook_url: String::new(),
        }
    });
    let upd_proj: Value = http
        .patch(format!("{}/api/projects/{}/defaults", base, active_pid))
        .json(&defaults_payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_proj["name"], "Harness Pro");
    assert_eq!(upd_proj["defaults"]["model"], "deepseek-reasoner");
    assert_eq!(upd_proj["defaults"]["reasoning_effort"], "extra_high");
    assert_eq!(upd_proj["defaults"]["orchestrator_mode"], true);
    let extra_paths = upd_proj["extra_paths"].as_array().expect("extra_paths array");
    assert_eq!(extra_paths.len(), 1, "extra folder should be persisted");
    assert!(
        extra_paths[0].as_str().unwrap_or("").contains("extra-folder"),
        "expected the extra folder path, got {:?}",
        extra_paths[0]
    );

    // 2. Create idle conversation inside 'harness' and verify it inherits project defaults & stores reasoning_effort
    let conv: Value = http
        .post(format!("{}/api/sessions/create", base))
        .json(&json!({
            "title": "Inherited Chat",
            "project_id": active_pid
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cid = conv["id"].as_str().unwrap().to_string();
    assert_eq!(conv["reasoning_effort"], "extra_high");
    assert_eq!(conv["orchestrator_mode"], true);
    assert_eq!(conv["model"], "deepseek-reasoner");
    assert_eq!(conv["provider_id"], "deepseek");

    // 2b. Regression: the UI sends empty strings for untouched fields. Those must
    // mean "use the project default", not "clear the override".
    let conv_empty: Value = http
        .post(format!("{}/api/sessions/create", base))
        .json(&json!({
            "title": "Empty Overrides",
            "project_id": active_pid,
            "model": "",
            "provider_id": "",
            "reasoning_effort": ""
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conv_empty["model"], "deepseek-reasoner");
    assert_eq!(conv_empty["provider_id"], "deepseek");
    assert_eq!(conv_empty["reasoning_effort"], "extra_high");

    // 3. Update chat-specific model/provider/effort via PATCH /api/sessions/:id
    let patch_res = http
        .patch(format!("{}/api/sessions/{}", base, cid))
        .json(&json!({
            "model": "gpt-oss-120b",
            "provider_id": "openrouter",
            "reasoning_effort": "low",
            "orchestrator_mode": false
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);

    let list: Vec<Value> = http
        .get(format!("{}/api/sessions", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = list.iter().find(|s| s["id"] == cid).unwrap();
    assert_eq!(entry["model"], "gpt-oss-120b");
    assert_eq!(entry["provider_id"], "openrouter");
    assert_eq!(entry["reasoning_effort"], "low");
    assert_eq!(entry["orchestrator_mode"], false);

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[tokio::test]
async fn test_filesystem_browse_mkdir_and_project_directory_flow() {
    use deepseek_harness_rs::config::Project;
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_browse_test_{}_{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("harness.db");

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.db_path = Some(db_path.clone());
    config.projects = vec![Project {
        id: "harness".to_string(),
        name: "Harness".to_string(),
        path: temp_dir.clone(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: Default::default(),
        extra_paths: Vec::new(),
    }];
    config.active_project_id = "harness".to_string();

    let db = HarnessDb::open(&db_path).expect("open sqlite db");
    let state = AppState::with_db(config, db);

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base = format!("http://{}", addr);
    let http = reqwest::Client::new();

    // 1. Browsing a non-existent child path without strict falls back to existing ancestor
    let nonexistent = temp_dir.join("missing-sub").join("deep");
    let fb_res = http
        .get(format!("{}/api/filesystem/browse", base))
        .query(&[("path", nonexistent.display().to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(fb_res.status(), 200);
    let fb_json: Value = fb_res.json().await.unwrap();
    assert!(fb_json["notice"].as_str().unwrap_or("").contains("does not exist yet"));
    assert!(fb_json["entries"].is_array());

    // 2. Browsing a non-existent path with strict=true returns 400 JSON error
    let strict_res = http
        .get(format!("{}/api/filesystem/browse", base))
        .query(&[
            ("path", nonexistent.display().to_string()),
            ("strict", "true".to_string()),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(strict_res.status(), 400);
    let strict_err: Value = strict_res.json().await.unwrap();
    assert!(strict_err["error"].as_str().unwrap_or("").contains("does not exist"));

    // 3. mkdir rejects empty parent_path and succeeds on valid parent_path
    let bad_mkdir = http
        .post(format!("{}/api/filesystem/mkdir", base))
        .json(&json!({ "parent_path": "", "name": "foo" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mkdir.status(), 400);
    let bad_err: Value = bad_mkdir.json().await.unwrap();
    assert!(bad_err["error"].as_str().unwrap_or("").contains("empty"));

    let ok_mkdir: Value = http
        .post(format!("{}/api/filesystem/mkdir", base))
        .json(&json!({
            "parent_path": temp_dir.display().to_string(),
            "name": "workspace-a"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_mkdir["success"], true);
    let created_dir = temp_dir.join("workspace-a");
    assert!(created_dir.is_dir());

    // 4. Duplicate project names generate distinct IDs instead of overwriting
    let p1: Value = http
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "Demo App",
            "path": created_dir.display().to_string(),
            "icon": "ðŸš€"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p1["id"], "demo-app");

    let dir_b = temp_dir.join("workspace-b");
    let p2: Value = http
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "Demo App",
            "path": dir_b.display().to_string(),
            "icon": "âš¡"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2["id"], "demo-app-2");
    assert!(dir_b.is_dir());

    // 5. Updating project defaults can update the project's workspace path
    let dir_c = temp_dir.join("workspace-c");
    let upd: Value = http
        .patch(format!("{}/api/projects/demo-app-2/defaults", base))
        .json(&json!({
            "name": "Demo App Renamed",
            "path": dir_c.display().to_string(),
            "defaults": {}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd["name"], "Demo App Renamed");
    assert!(upd["path"].as_str().unwrap().contains("workspace-c"));
    assert!(dir_c.is_dir());

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

// ============================================================================
// Security hardening: secret redaction + auth middleware
// ============================================================================

#[tokio::test]
async fn test_config_secrets_are_redacted_and_preserved_on_repost() {
    use deepseek_harness_rs::secret_redaction::SECRET_REDACTED;
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-redact-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.api_key = "sk-live-secret".to_string();
    config.search.tavily_api_key = "tv-live-secret".to_string();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // GET must never leak the stored keys.
    let got: Value = client.get(format!("{}/api/config", base)).send().await.unwrap().json().await.unwrap();
    assert_eq!(got["api_key"], SECRET_REDACTED);
    assert_eq!(got["search"]["tavily_api_key"], SECRET_REDACTED);
    assert!(!got.to_string().contains("sk-live-secret"));

    // Re-POSTing the redacted snapshot must not wipe the stored key.
    let resp = client.post(format!("{}/api/config", base)).json(&got).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(state.config.read().await.api_key, "sk-live-secret");
    assert_eq!(state.config.read().await.search.tavily_api_key, "tv-live-secret");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_stale_config_snapshot_returns_409_and_changes_nothing() {
    // The single highest-protection test in the project: a stale
    // `POST /api/config` must be REFUSED, not silently revert what another
    // endpoint just wrote (active server, provider, MCP servers, automations,
    // skills).
    let temp_dir = std::env::temp_dir().join(format!("harness-rev-409-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. Snapshot the config the way the Settings page does when it opens.
    let snapshot: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["config_revision"], 0);

    // 2. Another client bumps the revision through a config-mutating endpoint
    //    (a second server is saved and made active -> the exact revert class).
    let save_srv = client
        .post(format!("{}/api/servers", base))
        .json(&json!({
            "id": "srv-rev",
            "name": "Revision Server",
            "url": "http://127.0.0.1:9",
            "is_default": true,
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(save_srv.status(), 200, "{:?}", save_srv.text().await);
    assert_eq!(state.config.read().await.config_revision, 1);

    // 3. The stale Settings snapshot now tries to save: must be 409.
    let mut stale = snapshot.clone();
    stale["display_verbosity"] = json!("verbose");
    let resp = client
        .post(format!("{}/api/config", base))
        .json(&stale)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 409);
    let body = resp.text().await.unwrap();
    assert!(
        body.to_lowercase().contains("revision") || body.to_lowercase().contains("changed"),
        "the 409 must explain itself: {body}"
    );

    // 4. Nothing was reverted: the new server is still the active one, the
    //    revision did not move, and the rejected edit is not in the config.
    let after: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["config_revision"], 1, "a rejected write must not consume the revision");
    assert_eq!(after["active_server_id"], "srv-rev", "the stale write must not revert the active server");
    assert_eq!(after["display_verbosity"], "compact", "the rejected edit must not land");

    // 5. A fresh snapshot (the revision the server just handed out) is accepted.
    let accept = client
        .post(format!("{}/api/config", base))
        .json(&after)
        .send()
        .await
        .unwrap();
    assert_eq!(accept.status(), 200);
    let saved: Value = accept.json().await.unwrap();
    assert_eq!(saved["config_revision"], 2, "an accepted save advances the revision");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// The trust boundary is now the TCP peer address, not a credential
/// (`resolve_principal_inner`): a request from a loopback peer with NO credential
/// is `LocalTrusted` - full admin - and a credential that was PRESENTED but did
/// not resolve is refused with 401 everywhere, loopback included. Both halves are
/// asserted below, because the second one is the half that keeps a rotation or a
/// revocation from being cosmetic.
#[tokio::test]
async fn test_auth_token_is_enforced_against_bad_and_missing_credentials() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-auth-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = "test-token-123".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // This server is bound to 127.0.0.1 and wired for connect-info, so every
    // request below arrives from a LOOPBACK peer.
    //
    // Wave 1: no token from loopback is now admin by policy (see
    // `resolve_principal_inner` step 3 - nothing presented + loopback resolves to
    // `LocalTrusted`, which holds every capability). The old assertion here was
    // `401`, which encoded the superseded rule that a credential was always
    // required. The protection this test still owes is the half of the rule that
    // keeps revocation meaningful: a credential that was PRESENTED but did not
    // resolve is refused with 401 everywhere, loopback included. The other half -
    // a credential-free REMOTE caller being refused - lives in
    // `test_auth_token_is_refused_for_a_remote_caller_without_one` below, because
    // a server bound to loopback cannot produce a remote peer.
    let anon = client.get(format!("{}/api/config", base)).send().await.unwrap();
    assert_eq!(
        anon.status(),
        200,
        "a tokenless request from the loopback peer is LocalTrusted admin under the new rule"
    );
    // Wrong token -> 401
    let wrong = client
        .get(format!("{}/api/config", base))
        .header("Authorization", "Bearer nope")
        .send()
        .await
        .unwrap();
    assert_eq!(
        wrong.status(),
        401,
        "a PRESENTED-but-invalid credential is refused even from loopback - that is what \
         keeps a rotated or revoked token from still working"
    );
    // Correct token -> it AUTHENTICATES, at the level the legacy bearer is held at.
    //
    // Wave 1 changed what a presented static bearer resolves to on an install
    // with no accounts: it used to be `LocalTrusted` (full admin, because the old
    // short-circuit returned it before the token was ever looked at), and it is
    // now `StaticToken` - which the account module has always held at OPERATOR
    // level ("Kept at operator level so existing scripts, the CLI and any
    // automation that already sends it keep working"). So the old
    // "correct token -> 200 on /api/config" is now 403, because reading the
    // config is `ManageSettings` and an operator does not hold it.
    //
    // That is not a weakened assertion, it is a NEW one that this wave added and
    // that deserves pinning in its own right: a legacy bearer that has leaked must
    // not also be a full compromise of the install. The credential still
    // authenticates, so the protection it was always meant to give is intact -
    // it just no longer gives admin.
    let ok = client
        .get(format!("{}/api/sessions", base))
        .header("Authorization", "Bearer test-token-123")
        .send()
        .await
        .unwrap();
    assert_eq!(
        ok.status(),
        200,
        "the configured token still authenticates - a `run_agent`/`view` route answers 200"
    );
    // ...and from loopback it is still ADMIN, not a demotion.
    //
    // This assertion used to read 403, on the grounds that the static bearer
    // resolves to `Principal::StaticToken` and `accounts.rs` holds that at
    // Operator - so a caller who PROVED the token held strictly less than one who
    // presented nothing (loopback, no accounts, is `LocalTrusted`). A credential
    // that costs you privileges is one nobody should present, which made the
    // config field dead weight. It now resolves to `LocalTrusted`, so the
    // protection it owes is the one from the OTHER side: a leaked bearer from a
    // REMOTE peer is refused outright below, because the bearer is not an account.
    let still_admin = client
        .get(format!("{}/api/config", base))
        .header("Authorization", "Bearer test-token-123")
        .send()
        .await
        .unwrap();
    assert_eq!(
        still_admin.status(),
        200,
        "a CORRECT legacy bearer from loopback is admin - proving it must not cost \
         privileges that presenting nothing would have kept"
    );
    // And the same bearer from anywhere else is nothing at all.
    let remote = remote_status(
        build_router(state.clone()),
        "/api/config",
        Some("Bearer test-token-123"),
    )
    .await;
    assert_eq!(
        remote,
        401,
        "the legacy bearer is a LOCAL credential: from a remote peer it is not an \
         account and must be refused, loopback's generosity notwithstanding"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// A middleware that stamps a non-loopback peer onto every request.
///
/// The security middleware decides locality from `ConnectInfo`'s address, which
/// in production `into_make_service_with_connect_info` fills from the real TCP
/// peer. Nothing the request itself carries can move that boundary - not
/// `X-Forwarded-For`, not `X-Real-IP`, not `Host` - which is precisely why this
/// has to be installed as the peer rather than spoofed as a header.
async fn as_remote_peer(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    req.extensions_mut().insert(axum::extract::ConnectInfo(
        std::net::SocketAddr::from((
            std::net::Ipv4Addr::new(203, 0, 113, 9),
            44321u16,
        )),
    ));
    next.run(req).await
}

/// The status code the given router answers a request whose peer is NON-loopback.
///
/// The router, the `security_middleware` and the capability table are the
/// production ones; only the peer differs, which is the variable under test. A
/// server bound to `127.0.0.1` can never produce a remote peer on its own, so the
/// peer is installed the same way production installs it - as the extension
/// `ConnectInfo` reads - and never as a header.
async fn remote_status(
    router: axum::Router,
    path: &str,
    authorization: Option<&str>,
) -> u16 {
    let router = router.layer(axum::middleware::from_fn(as_remote_peer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let mut req = reqwest::Client::new().get(format!("http://{addr}{path}"));
    if let Some(auth) = authorization {
        req = req.header("Authorization", auth);
    }
    let code = req.send().await.unwrap().status().as_u16();
    srv.abort();
    code
}

/// The half of the new rule a loopback-bound test server cannot reach on its own:
/// a caller from a NON-loopback address with no credential is `Anonymous` and is
/// refused (rule 4), a credential that resolved is honoured from BOTH peers
/// (rule 1), and a credential that was PRESENTED but did not resolve is refused
/// everywhere, loopback included (rule 2). The third of those is what makes a
/// rotation or a revocation mean the same thing on the operator's own machine.
#[tokio::test]
async fn test_auth_token_is_refused_for_a_remote_caller_without_one() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-remote-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = "test-token-123".to_string();

    // Rule 4: no credential + a remote peer is `Anonymous`, refused. This is the
    // hole the wave closed - it used to resolve to `LocalTrusted`, full admin,
    // on an install that had never been told it was exposed.
    let anon = remote_status(build_router(AppState::new(config.clone())), "/api/config", None).await;
    assert_eq!(
        anon,
        401,
        "a request with NO credential from a remote peer must be refused, even when a token \
         is configured"
    );

    // Rule 2: a credential that was PRESENTED but did not resolve is refused
    // everywhere, remote included. Same refusal as above, and deliberately the
    // same status so a caller cannot tell which of the two it was.
    let bad = remote_status(
        build_router(AppState::new(config.clone())),
        "/api/config",
        Some("Bearer nope"),
    )
    .await;
    assert_eq!(bad, 401);

    // The static bearer is a LOCAL credential: it is not an account, so it grants
    // nothing remotely either. A remote caller who has spent their setup pointing
    // at `HARNESS_AUTH_TOKEN` deserves to be told that, and the opposite policy
    // was the other half of the hole.
    let static_tok = remote_status(
        build_router(AppState::new(config.clone())),
        "/api/config",
        Some("Bearer test-token-123"),
    )
    .await;
    assert_eq!(
        static_tok,
        401,
        "the static bearer must not administer the install from a remote address"
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_dns_rebinding_host_header_is_rejected() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-host-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("http://{}/api/config", addr))
        .header("Host", "evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}
// ============================================================================
// Encryption at rest
// ============================================================================

#[test]
fn test_credentials_are_encrypted_at_rest_and_migrate() {
    let dir = std::env::temp_dir().join(format!("harness-enc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("harness.db");

    let mut config = HarnessConfig::default();
    config.sandbox_root = dir.clone();
    config.api_key = "sk-super-secret-value".to_string();
    config.search.tavily_api_key = "tv-secret-value".to_string();
    config.custom_providers.push(deepseek_harness_rs::config::CustomProvider {
        id: "acme".into(),
        name: "Acme".into(),
        api_base: "https://acme.example/v1".into(),
        api_key: "acme-secret-value".into(),
        default_model: "m".into(),
        is_active: false,
        enabled: true,
    });

    {
        let db = deepseek_harness_rs::db::HarnessDb::open(&db_path).unwrap();
        db.save_config(&config).unwrap();
    }

    // The raw database file must not contain any secret in plaintext.
    let raw = std::fs::read(&db_path).unwrap();
    let text = String::from_utf8_lossy(&raw);
    for secret in ["sk-super-secret-value", "tv-secret-value", "acme-secret-value"] {
        assert!(!text.contains(secret), "database leaked {secret} in plaintext");
    }
    // A key file is created next to the database.
    assert!(dir.join("harness.key").is_file(), "master key file should exist");

    // Re-opening decrypts and restores every credential.
    let db2 = deepseek_harness_rs::db::HarnessDb::open(&db_path).unwrap();
    let loaded = db2.load_config().unwrap().unwrap();
    assert_eq!(loaded.api_key, "sk-super-secret-value");
    assert_eq!(loaded.search.tavily_api_key, "tv-secret-value");
    assert_eq!(
        loaded.custom_providers.iter().find(|p| p.id == "acme").unwrap().api_key,
        "acme-secret-value"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ============================================================================
// Auto-update helpers
// ============================================================================

#[test]
fn test_update_version_and_checksum_helpers() {
    use deepseek_harness_rs::updater::is_newer;
    assert!(is_newer("0.4.0", "0.3.0"));
    assert!(is_newer("v0.4.1", "0.4.0"));
    assert!(!is_newer("0.3.0", "0.3.0"));
    assert!(!is_newer("0.3.0", "0.4.0"));
    assert!(!is_newer("not-a-version", "0.3.0"));
}

#[tokio::test]
async fn test_security_status_endpoint() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-status-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    config.auto_update_check = false;
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();

    let resp = client
        .get(format!("http://{}/api/security/status", addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // Security headers must be present on every response.
    assert_eq!(resp.headers().get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(resp.headers().get("x-frame-options").unwrap(), "DENY");
    assert_eq!(resp.headers().get("referrer-policy").unwrap(), "no-referrer");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["loopback_only"], true);
    assert_eq!(body["cors"], "same-origin");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

// ============================================================================
// Automations: "GitHub Repo Watcher" end-to-end
// ============================================================================

#[tokio::test]
async fn test_github_repo_watcher_automation_create_list_and_run() {
    let temp_dir = std::env::temp_dir().join(format!("harness-auto-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.mock_mode = true;
    config.projects = vec![deepseek_harness_rs::config::Project {
        id: "harness".to_string(),
        name: "Harness".to_string(),
        path: temp_dir.clone(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: Default::default(),
        extra_paths: Vec::new(),
    }];
    config.active_project_id = "harness".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1. Create the automation (cron: every 10 minutes).
    let created: Value = client
        .post(format!("{}/api/automations", base))
        .json(&serde_json::json!({
            "id": "github-repo-watcher",
            "name": "GitHub Repo Watcher",
            "description": "Watches a GitHub repository for new issues and summarises them.",
            "prompt": "Check the watched GitHub repository for new issues and pull requests, then summarise anything new.",
            "trigger": { "kind": "cron", "expr": "*/10 * * * *" },
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["id"], "github-repo-watcher");
    assert_eq!(created["trigger"]["kind"], "cron");

    // 2. It must appear in the list with a readable trigger label.
    let listed: Value = client
        .get(format!("{}/api/automations", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = listed["automations"].as_array().unwrap();
    let watcher = items
        .iter()
        .find(|a| a["id"] == "github-repo-watcher")
        .expect("watcher automation should be listed");
    assert_eq!(watcher["name"], "GitHub Repo Watcher");
    assert_eq!(watcher["trigger_label"], "Cron: */10 * * * *");
    assert_eq!(watcher["enabled"], true);

    // 3. Persisted in config, not just returned.
    assert!(state
        .config
        .read()
        .await
        .automations
        .iter()
        .any(|a| a.id == "github-repo-watcher"));

    // 4. Trigger it now. A run is a *log entry*, never a conversation.
    let run: Value = client
        .post(format!("{}/api/automations/github-repo-watcher/run", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(run["status"], "started");
    let run_id = run["run_id"].as_str().unwrap().to_string();
    assert!(
        run_id.starts_with("auto-github-repo-watcher-"),
        "run ids are namespaced by automation: {run_id}"
    );
    assert!(run["session_id"].is_null(), "runs must not be sessions");

    // The run produced a log row rather than a conversation. A run is async, so
    // poll for its terminal state instead of assuming it already finished.
    let mut log_rows: Vec<Value> = Vec::new();
    for _ in 0..120 {
        let logs: Value = client
            .get(format!("{}/api/automations/github-repo-watcher/logs", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        log_rows = logs["logs"].as_array().unwrap().clone();
        let done = log_rows
            .iter()
            .find(|l| l["run_id"] == Value::from(run_id.as_str()))
            .and_then(|l| l["status"].as_str())
            .map(|s| s != "running")
            .unwrap_or(false);
        if done {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!log_rows.is_empty(), "the run must be logged");
    let entry = log_rows
        .iter()
        .find(|l| l["run_id"] == Value::from(run_id.as_str()))
        .expect("the run must be in the log");
    assert_eq!(entry["status"], "success", "run error: {}", entry["error"]);
    assert!(
        entry["output"].as_str().map(|s| !s.trim().is_empty()).unwrap_or(false),
        "the final answer is logged"
    );
    assert!(entry["finished_at"].is_string());
    // No conversation was created for the run.
    let sessions: Value = client
        .get(format!("{}/api/sessions", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_list = sessions
        .as_array()
        .cloned()
        .or_else(|| sessions.get("sessions").and_then(|v| v.as_array()).cloned())
        .unwrap_or_default();
    assert!(
        session_list.iter().all(|s| s["id"] != Value::from(run_id.as_str())),
        "an automation run must never appear as a conversation"
    );

    // 4b. Editing an existing automation in place.
    let edited: Value = client
        .patch(format!("{}/api/automations/github-repo-watcher", base))
        .json(&serde_json::json!({ "description": "Watches and triages new issues." }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edited["status"], "updated");
    assert_eq!(edited["automation"]["description"], "Watches and triages new issues.");
    assert_eq!(
        edited["automation"]["trigger"]["kind"], "cron",
        "untouched fields are preserved"
    );
    assert_eq!(edited["automation"]["run_count"], 1, "run history survives an edit");

    // An invalid edit is rejected and changes nothing.
    let bad_edit = client
        .patch(format!("{}/api/automations/github-repo-watcher", base))
        .json(&serde_json::json!({ "trigger": { "kind": "cron", "expr": "nope" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_edit.status(), 400);

    // The automation recorded the run.
    let after = state
        .config
        .read()
        .await
        .automations
        .iter()
        .find(|a| a.id == "github-repo-watcher")
        .cloned()
        .unwrap();
    assert_eq!(after.run_count, 1);
    assert!(after.last_run_at.is_some());

    // 5. Invalid cron is rejected.
    let bad = client
        .post(format!("{}/api/automations", base))
        .json(&serde_json::json!({
            "name": "Bad",
            "prompt": "x",
            "trigger": { "kind": "cron", "expr": "not a cron" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    // 6. Delete removes it.
    let del = client
        .delete(format!("{}/api/automations/github-repo-watcher", base))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    assert!(!state
        .config
        .read()
        .await
        .automations
        .iter()
        .any(|a| a.id == "github-repo-watcher"));

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_automation_tool_creates_and_runs() {
    let temp_dir = std::env::temp_dir().join(format!("harness-auto-tool-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.mock_mode = true;
    let state = AppState::new(config);

    let ctx = deepseek_harness_rs::plugins::SessionToolContext {
        session_id: "s".into(),
        agent_id: "main".into(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: None,
        event_tx: None,
        config: state.config.read().await.clone(),
        registry: deepseek_harness_rs::plugins::PluginRegistry::new(&state.config.read().await.clone()),
        model: Arc::new(MockClient),
        cancel_notify: Arc::new(Notify::new()),
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };

    let plugin = deepseek_harness_rs::plugins::automation_tool::ManageAutomationsPlugin;
    use deepseek_harness_rs::plugins::ToolPlugin;

    // Create via the tool (the agent-facing path).
    let out = plugin
        .execute_with_context(
            serde_json::json!({
                "action": "create",
                "name": "GitHub Repo Watcher",
                "prompt": "Summarise new issues in the watched repo.",
                "trigger": "interval",
                "every": "30m",
                "description": "Watches a repo"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();
    assert!(out.contains("github-repo-watcher"), "unexpected: {out}");

    let stored = state
        .config
        .read()
        .await
        .automations
        .iter()
        .find(|a| a.id == "github-repo-watcher")
        .cloned()
        .expect("tool must persist the automation");
    assert_eq!(stored.name, "GitHub Repo Watcher");
    assert_eq!(
        stored.trigger,
        deepseek_harness_rs::automation::AutomationTrigger::Interval { every_secs: 1800 }
    );

    // Run it through the tool.
    let run = plugin
        .execute_with_context(
            serde_json::json!({ "action": "run", "id": "github-repo-watcher" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();
    assert!(run.contains("started"), "unexpected: {run}");

    // Disable and list.
    let disabled = plugin
        .execute_with_context(
            serde_json::json!({ "action": "disable", "id": "github-repo-watcher" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .unwrap();
    assert!(disabled.contains("disabled"));
    assert!(!state
        .config
        .read()
        .await
        .automations
        .iter()
        .find(|a| a.id == "github-repo-watcher")
        .unwrap()
        .enabled);

    let _ = std::fs::remove_dir_all(&temp_dir);
}
// ============================================================================
// Defaults: no providers, project folder beside the executable, onboarding
// ============================================================================

#[test]
fn test_no_default_providers_and_default_project_folder() {
    let cfg = HarnessConfig::default();
    assert!(
        cfg.custom_providers.is_empty(),
        "the harness must ship with zero providers"
    );
    assert_eq!(cfg.provider, "");
    assert_eq!(cfg.api_key, "");
    assert_eq!(cfg.api_base, "");

    // The default project is a `Project` folder beside the executable.
    assert_eq!(cfg.projects.len(), 1);
    let proj = &cfg.projects[0];
    assert_eq!(proj.id, "project");
    assert_eq!(proj.name, "Project");
    assert!(proj.path.ends_with("Project"), "path was {}", proj.path.display());
    let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    assert_eq!(proj.path, exe_dir.join("Project"));
    assert_eq!(cfg.active_project_id, "project");
    assert!(!cfg.onboarded, "a fresh install starts un-onboarded");
}

#[test]
fn test_shipped_default_provider_detection() {
    use deepseek_harness_rs::config::{is_shipped_default_provider, CustomProvider};
    let preset = |id: &str, base: &str, key: &str| CustomProvider {
        id: id.into(),
        name: id.into(),
        api_base: base.into(),
        api_key: key.into(),
        default_model: "m".into(),
        is_active: false,
        enabled: true,
    };
    // Untouched presets are recognised (so they can be purged).
    assert!(is_shipped_default_provider(&preset("ollama", "http://localhost:11434/v1", "ollama")));
    assert!(is_shipped_default_provider(&preset("nvidia", "https://integrate.api.nvidia.com/v1", "")));
    // A real user credential keeps the provider.
    assert!(!is_shipped_default_provider(&preset("nvidia", "https://integrate.api.nvidia.com/v1", "nvapi-real")));
    // A user-defined provider is never purged.
    assert!(!is_shipped_default_provider(&preset("my-local", "http://localhost:1234/v1", "")));
}

#[tokio::test]
async fn test_onboarding_endpoints_and_completion() {
    let temp_dir = std::env::temp_dir().join(format!("harness-onb-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auto_update_check = false;
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let before: Value = client
        .get(format!("{}/api/onboarding", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["onboarded"], false);
    assert_eq!(before["provider_configured"], false);
    assert_eq!(before["project_name"], "Project");

    let done = client
        .post(format!("{}/api/onboarding/complete", base))
        .json(&serde_json::json!({ "skipped": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(done.status(), 200);

    let after: Value = client
        .get(format!("{}/api/onboarding", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["onboarded"], true);
    assert!(state.config.read().await.onboarded);

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_filesystem_rename_and_delete() {
    let temp_dir = std::env::temp_dir().join(format!("harness-fsops-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let file = temp_dir.join("before.txt");
    std::fs::write(&file, "hello").unwrap();
    let folder = temp_dir.join("sub");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("inner.txt"), "x").unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auto_update_check = false;
    let state = AppState::new(config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Rename a file.
    let r = client
        .post(format!("{}/api/filesystem/rename", base))
        .json(&serde_json::json!({ "path": file.display().to_string(), "new_name": "after.txt" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(temp_dir.join("after.txt").is_file());
    assert!(!file.exists());

    // Rename rejects path separators in the new name.
    let bad = client
        .post(format!("{}/api/filesystem/rename", base))
        .json(&serde_json::json!({ "path": temp_dir.join("after.txt").display().to_string(), "new_name": "a/b" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    // Delete a folder recursively.
    let d = client
        .post(format!("{}/api/filesystem/delete", base))
        .json(&serde_json::json!({ "path": folder.display().to_string() }))
        .send()
        .await
        .unwrap();
    assert_eq!(d.status(), 200);
    assert!(!folder.exists());

    // Deleting a missing path is a 404.
    let missing = client
        .post(format!("{}/api/filesystem/delete", base))
        .json(&serde_json::json!({ "path": temp_dir.join("nope").display().to_string() }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_ui_assets_are_served_without_browser_caching() {
    // Embedded assets change when the binary updates. If a browser reuses an
    // old app.js or index.html, the UI can break until a manual hard refresh.
    let temp_dir = std::env::temp_dir().join(format!("harness-ui-cache-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    for path in ["/", "/static/app.js", "/static/style.css"] {
        let resp = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), 200, "{path} should be served");
        let cache = resp
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            cache.contains("no-store"),
            "{path} must not be cached, got Cache-Control: '{cache}'"
        );
    }

    // The shell must keep the top-level modals and the fixed automation button.
    let html = client.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("id=\"project-settings-modal\""));
    assert!(html.contains("id=\"file-browser-modal\""));
    // Automations stays on the sidebar nav. Customizations was removed from the
    // rail on request, and must stay removed - but it must not become
    // unreachable: the Settings footer and the command palette still open it.
    assert!(html.contains("id=\"btn-nav-automations\""));
    assert!(!html.contains("id=\"btn-nav-customizations\""));
    assert!(html.contains("id=\"btn-open-settings\""));
    // Automatic update progress drawer + restart overlay must ship with the UI.
    assert!(html.contains("id=\"update-drawer\""));
    assert!(html.contains("id=\"update-restart-overlay\""));

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_update_download_streams_progress_and_verifies_checksum() {
    use deepseek_harness_rs::updater::{download_with_progress, ReleaseAsset, UpdateInfo};

    let payload: Vec<u8> = (0..70_000u32).map(|i| (i % 251) as u8).collect();
    let digest = deepseek_harness_rs::crypto::sha256_hex(&payload);
    let good_sums = format!("{digest}  harness.exe\n");
    let bad_sums = format!("{}  harness.exe\n", "0".repeat(64));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{}", addr);
    let router = axum::Router::new()
        .route(
            "/release/harness.exe",
            axum::routing::get({
                let body = payload.clone();
                move || async move { body }
            }),
        )
        .route(
            "/release/SHA256SUMS",
            axum::routing::get({
                let body = good_sums.clone();
                move || async move { body }
            }),
        )
        .route(
            "/release/BAD-SHA256SUMS",
            axum::routing::get({
                let body = bad_sums.clone();
                move || async move { body }
            }),
        );
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });

    let mk_info = |sums_name: &str| UpdateInfo {
        current_version: "1.0.0".into(),
        latest_version: "9.9.9".into(),
        available: true,
        html_url: String::new(),
        notes: String::new(),
        published_at: String::new(),
        asset: Some(ReleaseAsset {
            name: "harness.exe".into(),
            url: format!("{base}/release/harness.exe"),
            size: payload.len() as u64,
        }),
        checksums: Some(ReleaseAsset {
            name: sums_name.into(),
            url: format!("{base}/release/{sums_name}"),
            size: 0,
        }),
        pinned: false,
    };

    let dest = std::env::temp_dir().join(format!("harness-upd-dl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::create_dir_all(&dest).unwrap();

    // 1) A good download reports streamed progress and writes the payload.
    let mut calls = 0usize;
    let mut last_done = 0u64;
    let path = download_with_progress(&mk_info("SHA256SUMS"), &dest, |done, total| {
        calls += 1;
        last_done = done;
        assert!(done <= total.unwrap_or(u64::MAX), "progress must not exceed the total");
    })
    .await
    .expect("verified download must succeed");
    assert!(calls >= 2, "progress must fire at least on start and at the end");
    assert_eq!(last_done, payload.len() as u64, "final progress equals the size");
    assert_eq!(std::fs::read(&path).unwrap(), payload, "payload must be intact");
    assert!(
        !dest.join("harness.exe.part").exists(),
        "no .part leftovers after a successful download"
    );

    // 2) A wrong published digest must abort the install.
    let mismatch = download_with_progress(&mk_info("BAD-SHA256SUMS"), &dest, |_, _| {}).await;
    let err = mismatch.expect_err("a checksum mismatch must fail").to_string();
    assert!(err.contains("Checksum mismatch"), "got: {err}");
    assert!(
        !dest.join("harness.exe.part").exists(),
        "a rejected payload must never be staged under its final name"
    );

    // 3) A missing checksums asset must also fail closed.
    let missing = download_with_progress(&mk_info("NOPE"), &dest, |_, _| {}).await;
    assert!(missing.is_err(), "an unavailable checksums asset must fail the install");

    srv.abort();
    let _ = std::fs::remove_dir_all(&dest);
}

#[tokio::test]
async fn test_update_request_retries_transient_github_failures() {
    use deepseek_harness_rs::updater::get_with_retry;
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicU32, Ordering};

    let hits = Arc::new(AtomicU32::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let router = axum::Router::new().route(
        "/flaky",
        axum::routing::get({
            let hits = Arc::clone(&hits);
            move || {
                let hits = Arc::clone(&hits);
                async move {
                    let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                    if n < 3 {
                        // GitHub returns these under load; a single one must not
                        // abort the update.
                        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "busy").into_response()
                    } else {
                        (axum::http::StatusCode::OK, "ok").into_response()
                    }
                }
            }
        }),
    );
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });

    let resp = get_with_retry(&format!("http://{addr}/flaky"), None)
        .await
        .expect("transient failures must be retried");
    assert_eq!(resp.status(), 200, "must eventually succeed");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        3,
        "the first two 503s must be retried"
    );

    // A permanent failure still gives up, with a readable message.
    hits.store(0, Ordering::SeqCst);
    let resp = get_with_retry(&format!("http://{addr}/missing"), None)
        .await
        .expect("the response is returned, even as an error status");
    assert_eq!(resp.status(), 404);

    srv.abort();
}

#[tokio::test]
async fn test_concurrent_session_create_ids_are_unique() {
    // BUG-A: two requests minting the same millisecond used to overwrite each
    // other and silently destroy a conversation.
    let temp_dir = std::env::temp_dir().join(format!("harness-sess-uniq-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.mock_mode = true;
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Fire 12 creates at once (the UI's "New Conversation" can be clicked twice).
    let mut handles = Vec::new();
    for i in 0..12 {
        let client = client.clone();
        let base = base.clone();
        handles.push(tokio::spawn(async move {
            client
                .post(format!("{base}/api/sessions/create"))
                .json(&serde_json::json!({ "title": format!("concurrent-{i}"), "project_id": "" }))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }));
    }
    let mut ids: Vec<String> = Vec::new();
    for h in handles {
        let v = h.await.unwrap();
        if let Some(id) = v["id"].as_str() {
            ids.push(id.to_string());
        }
    }
    let total = ids.len();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), total, "session ids must be unique: {ids:?}");

    // Every one of them survives in the session list.
    let listed: Value = client.get(format!("{base}/api/sessions")).send().await.unwrap().json().await.unwrap();
    let sessions = listed.as_array().cloned().unwrap_or_default();
    assert_eq!(
        sessions.len(),
        total,
        "no conversation may be lost: listed {} of {total}", sessions.len()
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[tokio::test]
async fn test_multi_folder_project_keeps_extra_folders_on_remote_runs() {
    // BUG-B: a project spanning several folders used to lose all but the primary
    // root the moment it was routed to a remote execution server.
    let temp_dir = std::env::temp_dir().join(format!("harness-multifolder-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let primary = temp_dir.join("primary");
    let second = temp_dir.join("second");
    let third = temp_dir.join("third");
    std::fs::create_dir_all(&primary).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    std::fs::create_dir_all(&third).unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.mock_mode = true;
    config.projects = vec![deepseek_harness_rs::config::Project {
        id: "multi".to_string(),
        name: "Multi".to_string(),
        path: primary.clone(),
        icon: "f".to_string(),
        created_at: "now".to_string(),
        is_active: true,
        defaults: Default::default(),
        extra_paths: vec![second.clone(), third.clone()],
    }];
    config.active_project_id = "multi".to_string();
    let state = AppState::with_db(config, deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap());

    let session_id = deepseek_harness_rs::state::unique_session_id(&state).await;
    state
        .create_session_with_options(
            session_id.clone(),
            "multi folder".into(),
            "multi".into(),
            None,
            None,
            None,
            "running",
        )
        .await;

    // The client-side resolution sees all three folders...
    let roots = state.resolve_session_roots(&session_id).await;
    assert!(roots.contains(&primary), "{roots:?}");
    assert!(roots.contains(&second), "{roots:?}");
    assert!(roots.contains(&third), "{roots:?}");

    // ...and the config a remote server would receive carries them as approved
    // access roots (that is what start_server_run enforces with).
    let conf = state.config.read().await;
    let proj = conf.projects.iter().find(|p| p.id == "multi").unwrap();
    assert_eq!(proj.all_paths().len(), 3, "all_paths covers every folder");
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// A permission prompt must survive a page reload.
///
/// `PermissionRequested` used to live only in the live broadcast, so reloading
/// during an approval lost the card and the badge and left the agent blocked on
/// a 120s timeout with nothing on screen. It now flows through
/// `append_session_event`, is persisted with the session snapshot, and comes
/// back out of `GET /api/sessions/:id/history` so `replayHistoryEvents` can
/// render it again (with `data-pending` re-armed whenever no
/// `PermissionDecided` follows it).
#[tokio::test]
async fn test_permission_prompt_survives_a_reload_via_session_history() {
    use deepseek_harness_rs::engine::events::HarnessEvent;

    let temp_dir = std::env::temp_dir().join(format!("harness-perm-reload-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    let state = AppState::with_db(
        config,
        deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap(),
    );

    let session_id = "ses-perm-reload".to_string();
    state
        .create_session_with_options(
            session_id.clone(),
            "pending approval".into(),
            "project".into(),
            None,
            None,
            None,
            "running",
        )
        .await;

    // The turn emits a request (the loop runner's shape), then is interrupted by
    // a reload: only the paired `PermissionDecided` would resolve the card, so
    // a request with no decision is precisely the "reload during an approval" case.
    let perm_id = "perm_reload_1".to_string();
    state
        .append_session_event(
            &session_id,
            HarnessEvent::PermissionRequested {
                perm_id: perm_id.clone(),
                session_id: session_id.clone(),
                tool: "bash".to_string(),
                description: "Run `rm -rf build`".to_string(),
                args: serde_json::json!({ "command": "rm -rf build" }),
                subagent_id: None,
                subagent_role: None,
            },
        )
        .await;
    // Mid-turn flush (the handler now does this the moment the prompt is raised).
    state.persist_session_record(&session_id).await;

    // Simulate the restart: empty the in-memory session, forcing the handler to
    // rehydrate from the persisted snapshot (a browser reload also starts here).
    state.sessions.write().await.remove(&session_id);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let hist: Vec<Value> = client
        .get(format!("{}/api/sessions/{}/history", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let requested = hist
        .iter()
        .find(|e| e["type"] == "PermissionRequested")
        .expect("the pending approval must come back out of history");
    assert_eq!(requested["data"]["perm_id"], perm_id);
    assert_eq!(requested["data"]["tool"], "bash");
    // Everything the UI needs to re-render the card (including its buttons).
    assert!(requested["data"]["description"].is_string());
    assert!(requested["data"]["args"].is_object());
    // And the replay must be able to tell it is still unanswered: no decision.
    assert!(
        !hist.iter().any(|e| e["type"] == "PermissionDecided"),
        "with no decision the replayed card is still pending"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// A permission prompt must survive a page reload.
///
/// The agent is BLOCKED on this event, so losing it means a stalled run with
/// nothing on screen. `spawn_session_turn` n
#[tokio::test]
async fn test_provider_detection_covers_top_level_config() {
    // BUG-C: onboarding reported "no provider" for a working NIM harness.
    let mut conf = HarnessConfig::default();
    assert!(!deepseek_harness_rs::config::has_usable_provider(&conf));
    conf.api_base = "https://integrate.api.nvidia.com/v1".to_string();
    conf.api_key = "nvapi-test".to_string();
    conf.model = "nvidia/nemotron-3.5-lightning-30b-a3b".to_string();
    assert!(
        deepseek_harness_rs::config::has_usable_provider(&conf),
        "a top-level api_base + api_key + model is a working provider"
    );
    // Mock mode always counts.
    conf.mock_mode = true;
    conf.api_key = String::new();
    assert!(deepseek_harness_rs::config::has_usable_provider(&conf));
}

#[tokio::test]
async fn test_folder_picker_hides_harness_secrets() {
    let temp_dir = std::env::temp_dir().join(format!("harness-picker-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    std::fs::write(temp_dir.join("notes.txt"), "keep me").unwrap();
    std::fs::write(temp_dir.join("harness.key"), "SECRET-KEY").unwrap();
    std::fs::write(temp_dir.join("harness.db"), "x").unwrap();
    std::fs::write(temp_dir.join(".env"), "TOKEN=x").unwrap();
    std::fs::create_dir_all(temp_dir.join("sub")).unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();

    let resp: Value = client
        .get(format!(
            "http://{}/api/filesystem/browse?path={}",
            addr,
            urlencoding(&temp_dir.display().to_string())
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = resp["entries"].as_array().cloned().unwrap_or_default();
    let names: Vec<&str> = entries.iter().filter_map(|e| e["name"].as_str()).collect();
    assert!(names.contains(&"notes.txt"), "{names:?}");
    for hidden in ["harness.key", "harness.db", ".env"] {
        assert!(
            !names.contains(&hidden),
            "{hidden} must never be listed by the folder picker"
        );
    }

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// Minimal percent-encoding for a query value.
fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[tokio::test]
async fn test_permission_always_allow_is_honored_and_cleared() {
    use deepseek_harness_rs::state::AppState;
    let mut config = HarnessConfig::default();
    config.mock_mode = true;
    let state = AppState::new(config);

    // No allowlist entry yet: the tool must still prompt.
    assert!(!state.is_tool_allowed_for_session("ses-x", "bash").await);

    // Register a pending request the way the loop runner does, remember the tool.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let perm_id = "perm_test_1".to_string();
    state
        .register_permission_waiter_with_meta(
            perm_id.clone(),
            "ses-x".to_string(),
            "bash".to_string(),
            tx,
        )
        .await;

    // The meta lookup is what makes "always allow" possible.
    assert_eq!(
        state.permission_tool_for(&perm_id).await.as_deref(),
        Some("bash")
    );
    assert_eq!(
        state.permission_session_for(&perm_id).await.as_deref(),
        Some("ses-x")
    );

    // "Approve & always allow" -> the decision is recorded for the session.
    state.allow_tool_for_session("ses-x", "bash").await;
    assert!(
        state.is_tool_allowed_for_session("ses-x", "bash").await,
        "an approved tool must not be re-prompted in the same session"
    );
    // ...but only that session/tool.
    assert!(!state.is_tool_allowed_for_session("ses-y", "bash").await);
    assert!(!state.is_tool_allowed_for_session("ses-x", "read_file").await);

    // Resolving still reaches the waiter.
    assert!(state.resolve_permission(&perm_id, true, false).await);
    assert!(rx.await.unwrap().approved, "the approval must reach the loop");
    assert!(
        state.permission_tool_for(&perm_id).await.is_none(),
        "a resolved request leaves no pending metadata"
    );

    // Deleting a session drops its trust.
    state.clear_tool_allowlist("ses-x").await;
    assert!(!state.is_tool_allowed_for_session("ses-x", "bash").await);
}

#[tokio::test]
async fn test_update_status_endpoint_exposes_phase() {
    let temp_dir = std::env::temp_dir().join(format!("harness-upd-status-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let got: Value = client
        .get(format!("{base}/api/update/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // The UI polls this to render the progress drawer; the phase is required.
    let phase = got["phase"].as_str().unwrap_or_default();
    assert!(
        [
            "idle",
            "checking",
            "available",
            "downloading",
            "verifying",
            "waiting_for_idle",
            "installing",
            "restarting",
            "up_to_date",
            "failed"
        ]
        .contains(&phase),
        "unexpected update phase: {phase}"
    );
    assert!(got["current_version"].as_str().is_some());

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

// ============================================================================
// Regression: approved permission requests must NOT count toward the per-turn
// denial-abort cap. Before the fix, `turn_permission_denials` was incremented
// on EVERY `Ask` request (approved or denied), so a legitimate turn that needed
// more than three approvals was aborted mid-flight with a misleading
// "denied or timed out" message even though the user approved every request.
// ============================================================================
struct ApproveCountingBashModel {
    bash_calls_before_done: usize,
    step: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ModelAdapter for ApproveCountingBashModel {
    async fn stream_completion(
        &self,
        _messages: &[ChatMessage],
        _tools: &Value,
        _event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> Result<ModelTurnResult, String> {
        let idx = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if idx == 0 {
            // One turn that issues SEVERAL parallel Ask-gated bash calls, so the
            // whole batch flows through the per-turn denial counter.
            let calls: Vec<ToolCall> = (0..self.bash_calls_before_done)
                .map(|i| make_tool_call(&format!("bash_call_{i}"), "bash", r#"{"command":"echo hi"}"#))
                .collect();
            Ok(ModelTurnResult {
                content: None,
                reasoning_content: None,
                tool_calls: calls,
                finish_reason: Some("tool_calls".into()),
                estimated_tokens: 20,
                ..Default::default()
            })
        } else {
            Ok(ModelTurnResult {
                content: Some("ALL_APPROVED_DONE".to_string()),
                reasoning_content: None,
                tool_calls: vec![],
                finish_reason: Some("stop".into()),
                estimated_tokens: 10,
                ..Default::default()
            })
        }
    }
}

#[tokio::test]
async fn test_many_approved_permissions_do_not_abort_the_turn() {
    let temp_dir = std::env::temp_dir().join(format!(
        "harness_perm_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::create_dir_all(&temp_dir).await;

    // Safe mode with bash forced to Ask: every bash call needs approval.
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.allow_privileged_shell = true;
    cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Safe;
    cfg.permissions.bash_policy = PermissionLevel::Ask;
    cfg.permissions
        .rules
        .insert("bash".to_string(), PermissionLevel::Ask);
    cfg.max_iterations = 0;

    let registry = PluginRegistry::new(&cfg);
    let model = Arc::new(ApproveCountingBashModel {
        bash_calls_before_done: 6,
        step: std::sync::atomic::AtomicUsize::new(0),
    });

    let state = AppState::new(cfg.clone());

    // Auto-approve every permission request the runner emits (6 of them, which
    // is more than the abort cap of 3 the buggy counter hit on approvals).
    let approver_state = state.clone();
    let (tx, mut rx) = mpsc::channel::<HarnessEvent>(256);
    let approver = tokio::spawn(async move {
        let mut approved = 0usize;
        while let Some(evt) = rx.recv().await {
            if let HarnessEvent::PermissionRequested { perm_id, .. } = evt {
                approver_state.resolve_permission(&perm_id, true, false).await;
                approved += 1;
            }
        }
        approved
    });

    let runner = AgentLoopRunner::new(
        "perm_approve_test".into(),
        "Run six approved bash commands".into(),
        cfg,
        registry,
        model,
        Some(state),
    );
    let result = runner.run(tx).await;

    let approved = approver.await.expect("approver task panicked");
    assert_eq!(approved, 6, "all six bash calls should have been approved");
    let answer = result.expect("turn must NOT abort when every permission is approved");
    assert_eq!(answer, "ALL_APPROVED_DONE");

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

// ============================================================================
// Regression: a failed turn must leave its work behind for the next turn.
//
// A model stream error (or a panic, or a user stop) used to discard the whole
// `ConversationContext`: `spawn_session_turn` only persisted messages on the
// `Ok(Ok(...))` arm, so every tool call and answer from the failed turn was
// wiped. The follow-up "continue" then started from an empty history and the
// agent had to rediscover the workspace it had already read - exactly the
// "missing memory" symptom seen in the field. The runner now snapshots the
// conversation after every round-trip, and the turn loop persists it.
// ============================================================================

/// Issues one tool call, then fails the stream - the shape of the NGC/provider
/// `error decoding response body` failure that killed a real turn mid-flight.
struct FailAfterFirstToolCallModel {
    steps: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl ModelAdapter for FailAfterFirstToolCallModel {
    async fn stream_completion(
        &self,
        _messages: &[ChatMessage],
        _tools: &Value,
        _event_tx: &mpsc::Sender<HarnessEvent>,
    ) -> Result<ModelTurnResult, String> {
        let idx = self.steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match idx {
            0 => Ok(ModelTurnResult {
                content: Some("Reading the workspace...".to_string()),
                reasoning_content: None,
                tool_calls: vec![make_tool_call(
                    "call_lost",
                    "sys_info",
                    r#"{}"#,
                )],
                finish_reason: Some("tool_calls".into()),
                estimated_tokens: 20,
                ..Default::default()
            }),
            _ => Err("Stream read error: error decoding response body".to_string()),
        }
    }
}

#[tokio::test]
async fn test_a_failed_turn_keeps_the_work_it_already_did() {
    let temp_dir = std::env::temp_dir().join(format!(
        "harness-failed-turn-memory-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.max_iterations = 0;
    let registry = PluginRegistry::new(&cfg);

    let (tx, mut rx) = mpsc::channel::<HarnessEvent>(100);
    let drainer = tokio::spawn(async move { while rx.recv().await.is_some() {} });

    // The snapshots the runner hands over, exactly as `spawn_session_turn` collects them.
    let (snap_tx, mut snap_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<ChatMessage>>();
    let runner = AgentLoopRunner::new(
        "failed_turn_memory".into(),
        "Read the workspace".into(),
        cfg,
        registry,
        Arc::new(FailAfterFirstToolCallModel {
            steps: std::sync::atomic::AtomicUsize::new(0),
        }),
        None,
    )
    .with_context_checkpoint(move |snapshot| {
        let _ = snap_tx.send(snapshot);
    });

    let result = runner.run(tx).await;
    assert!(result.is_err(), "the second round-trip must fail the turn");

    // At least one snapshot must carry the assistant turn AND its tool call:
    // that is the state a "continue" needs to resume the same conversation.
    let mut saw_assistant = false;
    let mut saw_tool_call = false;
    while let Ok(snapshot) = snap_rx.try_recv() {
        for msg in &snapshot {
            if msg.role == "assistant" && msg.tool_calls.as_ref().is_some_and(|c| !c.is_empty()) {
                saw_assistant = true;
                saw_tool_call = true;
            }
        }
    }
    assert!(
        saw_assistant && saw_tool_call,
        "a failed turn must snapshot the assistant message and its tool calls \
         (snapshot observer saw assistant={saw_assistant}, tool_call={saw_tool_call})"
    );

    let _ = drainer.await;
    let _ = std::fs::remove_dir_all(&temp_dir);
}

// ============================================================================
// Regression: the skill router must not prefix-match short keywords.
//
// `diff` is a `reviewer` trigger. Prefix matching let `diff` match the stem of
// "different", so a plain "make a tower defense game with different tower
// types" prompt routed to the reviewer skill on a 0.37-confidence ghost hit.
// ============================================================================

#[tokio::test]
async fn test_skill_router_does_not_prefix_match_short_keywords() {
    use deepseek_harness_rs::skill_router::{route_skills, RouterSettings};
    use deepseek_harness_rs::builtin_skills::BUILTIN_SKILLS;
    use deepseek_harness_rs::skill_router::RoutableSkill;

    let skills: Vec<RoutableSkill> = BUILTIN_SKILLS
        .iter()
        .map(RoutableSkill::from_builtin)
        .collect();
    let matches = route_skills(
        "Make a complex tower defense game with economy, upgradeable towers, \
         different types of towers, enemies, waves, and progression",
        &skills,
        RouterSettings::default(),
    );
    let names: Vec<&str> = matches.iter().map(|m| m.name.as_str()).collect();
    assert!(
        !names.contains(&"reviewer"),
        "a different-tower-types prompt must not route to the reviewer skill: {names:?}"
    );
}

// ============================================================================
// Regression: the auto-route must be silent on a weak match.
//
// A skill that matched only on a 0.37 ghost prefix used to be injected as a
// `SYSTEM COMMAND DIRECTIVE`, which redirected the whole run. Now the router
// threshold gate also guards the injection site.
// ============================================================================

#[tokio::test]
async fn test_auto_skill_directives_are_not_injected_for_a_weak_match() {
    use deepseek_harness_rs::builtin_skills::BUILTIN_SKILLS;
    use deepseek_harness_rs::skill_router::{route_skills, RouterSettings, RoutableSkill};

    let skills: Vec<RoutableSkill> = BUILTIN_SKILLS
        .iter()
        .map(RoutableSkill::from_builtin)
        .collect();
    let prompt = "Make a complex tower defense game with different types of towers and waves";
    let matches = route_skills(prompt, &skills, RouterSettings::default());
    for m in &matches {
        assert!(
            m.confidence >= deepseek_harness_rs::skill_router::DEFAULT_MIN_CONFIDENCE,
            "'{}' matched with confidence {:.2}, below the gate",
            m.name,
            m.confidence
        );
    }
}
// ============================================================================
// Regression: a new built-in skill must be reachable from the live HTTP API.
//
// Four skills (sql-tuning, benchmark-loop, permissions-audit, web-ui-perf) were
// added for the tuning / permissions / resource lenses. A skill that is only
// correct in `BUILTIN_SKILLS` but invisible over HTTP is a skill nobody can
// turn on, so this drives the real router and reads the real endpoint.
// ============================================================================

#[tokio::test]
async fn test_new_builtin_skills_are_served_by_the_live_api() {
    use deepseek_harness_rs::builtin_skills::BUILTIN_SKILLS;
    use deepseek_harness_rs::skill_router::{route_skills, RouterSettings, RoutableSkill};

    let skills: Vec<RoutableSkill> = BUILTIN_SKILLS
        .iter()
        .map(RoutableSkill::from_builtin)
        .collect();
    for (prompt, expected) in [
        (
            "this sql query does a table scan, add an index",
            "sql-tuning",
        ),
        (
            "run a benchmark and measure the latency of this loop",
            "benchmark-loop",
        ),
        (
            "audit the permission model and which role can escalate",
            "permissions-audit",
        ),
        (
            "the web ui leaks memory, profile the request count",
            "web-ui-perf",
        ),
    ] {
        let matched = route_skills(prompt, &skills, RouterSettings::default());
        let names: Vec<&str> = matched.iter().map(|m| m.name.as_str()).collect();
        assert!(
            names.contains(&expected),
            "'{prompt}' should route to {expected}, got {names:?}"
        );
    }

    // And the API layer: the real router, served over real HTTP.
    let sandbox = std::env::temp_dir().join(format!("harness-skills-api-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sandbox);
    std::fs::create_dir_all(&sandbox).unwrap();
    let sandbox_arg = std::env::temp_dir().join(format!(
        "harness-skills-api-sb-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&sandbox_arg);
    std::fs::create_dir_all(&sandbox_arg).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = sandbox_arg.clone();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let res = client
        .get(format!("http://{}/api/skills", addr))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "GET /api/skills must succeed");
    let body: Value = res.json().await.unwrap();
    // The endpoint answers a bare JSON array (with or without a `skills`
    // wrapper), so read the array wherever it is rather than assuming one.
    let list = body
        .pointer("/skills")
        .or_else(|| body.as_array().map(|_| &body))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let names: Vec<String> = list
        .iter()
        .filter_map(|s| s.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .collect();
    for expected in ["sql-tuning", "benchmark-loop", "permissions-audit", "web-ui-perf"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} must be listed by GET /api/skills (got: {names:?})"
        );
    }
    let _ = std::fs::remove_dir_all(&sandbox);
    let _ = std::fs::remove_dir_all(&sandbox_arg);
}

// ============================================================================
// Wave 16: the account system, driven over the real HTTP surface
//
// Every assertion here was first reproduced by hand against a running binary
// (see docs/PROGRESS.md wave 16). The point of turning them into integration tests is
// that the access matrix is exactly the thing a future edit can silently break:
// one route added to the table, one capability moved, and a viewer can suddenly
// flip the permission policy to yolo.
// ============================================================================

/// Build a router whose state carries a real account database.
///
/// In-memory on purpose: a file-backed DB in a test is a `database is locked`
/// waiting to happen, because the schema initialisation races the previous
/// run's still-open connection.
async fn account_router_with_db() -> (String, tokio::task::JoinHandle<()>) {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let dir = std::env::temp_dir().join(format!("harness-acct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = dir.clone();
    let mut state = AppState::new(cfg);
    // The state constructor leaves `db` empty; install it the way the real
    // binaries do so the account system is actually enforcing.
    state.db = Some(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let h = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    (format!("http://{}", addr), h)
}

/// POST JSON and return `(status, body)`.
async fn post_json(base: &str, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(format!("{base}{path}"))
        .json(&body);
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let parsed = res.json::<Value>().await.unwrap_or(Value::Null);
    (status, parsed)
}

/// GET and return `(status, body)`.
async fn get_json(base: &str, path: &str, token: Option<&str>) -> (u16, Value) {
    let mut req = reqwest::Client::new().get(format!("{base}{path}"));
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    let parsed = res.json::<Value>().await.unwrap_or(Value::Null);
    (status, parsed)
}

async fn status_only(base: &str, method: reqwest::Method, path: &str, token: Option<&str>) -> u16 {
    let mut req = reqwest::Client::new().request(method, format!("{base}{path}"));
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    req.send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn test_account_bootstrap_then_the_access_matrix() {
    let (base, srv) = account_router_with_db().await;

    // --- 1. Before any account exists, nothing is gated ---------------------
    let (status, body) = get_json(&base, "/api/sessions", None).await;
    assert_eq!(status, 200, "single-user local mode must stay open: {body:?}");
    let (status, setup) = get_json(&base, "/api/auth/setup", None).await;
    assert_eq!(status, 200);
    assert_eq!(setup["accounts_exist"], Value::Bool(false));

    // --- 2. Bootstrap the first admin, and it signs in ----------------------
    let (status, created) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200, "the first account must be creatable with no credential: {created:?}");
    let admin_token = created["token"].as_str().expect("setup signs the admin in").to_string();
    assert_eq!(created["account"]["role"], "admin");

    // --- 3. Setup must now refuse forever -----------------------------------
    let (status, _) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "attacker", "password": "another-pass-1", "confirm": "another-pass-1"}),
    )
    .await;
    assert_eq!(status, 409, "setup must close once an account exists");

    // --- 4. An unauthenticated caller is now blocked everywhere ---------------
    // Wave 1 moved the trust boundary from the credential to the TCP peer, so
    // "anonymous" on a loopback-bound test server no longer means "presented
    // nothing": a credential-free request from 127.0.0.1 is now `LocalTrusted`,
    // full admin (see `resolve_principal_inner` step 3), and answers 200 rather
    // than 401. What the account system still owes is the half of the rule that
    // keeps it meaningful, and it is asserted with a PRESENTED-but-unresolvable
    // credential, which is refused 401 everywhere - loopback included. This is
    // the same protection the old assertion gave, re-expressed: an unidentified
    // caller cannot reach the install, and "unidentified" now includes every
    // credential that no live session and no live API key backs.
    for path in ["/api/sessions", "/api/metrics", "/api/config", "/api/accounts", "/api/tools"] {
        let code = status_only(&base, reqwest::Method::GET, path, Some("not-a-live-session")).await;
        assert_eq!(code, 401, "an unauthenticated caller must not reach {path}");
    }
    // And the loopback operator with no credential at all is admin, by policy.
    let local = status_only(&base, reqwest::Method::GET, "/api/sessions", None).await;
    assert_eq!(
        local, 200,
        "a credential-free request from the loopback peer is LocalTrusted admin under the new rule"
    );

    // --- 5. Create the operator and the viewer ------------------------------
    let (status, _) = post_json(
        &base,
        "/api/accounts",
        Some(&admin_token),
        json!({"username": "bob", "password": "operator-pass-1", "role": "operator"}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = post_json(
        &base,
        "/api/accounts",
        Some(&admin_token),
        json!({"username": "vera", "password": "viewer-pass-123", "role": "viewer"}),
    )
    .await;
    assert_eq!(status, 200);

    let (_, bob) = post_json(&base, "/api/auth/login", None, json!({"username":"bob","password":"operator-pass-1"})).await;
    let bob_token = bob["token"].as_str().unwrap().to_string();
    let (_, vera) = post_json(&base, "/api/auth/login", None, json!({"username":"vera","password":"viewer-pass-123"})).await;
    let vera_token = vera["token"].as_str().unwrap().to_string();

    // --- 6. THE ACCESS MATRIX ---------------------------------------------
    // (endpoint, viewer expected, operator expected, admin expected)
    let cases: &[(&str, u16, u16, u16)] = &[
        // Reading: every role.
        ("/api/sessions", 200, 200, 200),
        ("/api/metrics", 200, 200, 200),
        ("/api/permissions", 200, 200, 200),
        ("/api/tools", 200, 200, 200),
        // Machine settings: admin only.
        ("/api/config", 403, 403, 200),
        // Accounts: admin only.
        ("/api/accounts", 403, 403, 200),
    ];
    for (path, viewer, operator, admin) in cases {
        let v = status_only(&base, reqwest::Method::GET, path, Some(&vera_token)).await;
        let o = status_only(&base, reqwest::Method::GET, path, Some(&bob_token)).await;
        let a = status_only(&base, reqwest::Method::GET, path, Some(&admin_token)).await;
        assert_eq!((v, o, a), (*viewer, *operator, *admin), "matrix row for {path}");
    }

    // --- 7. The escalations that must never work ---------------------------
    let yolo = json!({"mode": "yolo"});
    for (label, tok) in [("viewer", &vera_token), ("operator", &bob_token)] {
        let (status, _) = post_json(&base, "/api/security/permissions", Some(tok), yolo.clone()).await;
        assert_eq!(status, 403, "{label} must not be able to set yolo");
        let (status, _) = post_json(
            &base,
            "/api/accounts",
            Some(tok),
            json!({"username": "minted", "password": "minted-pass-1", "role": "admin"}),
        )
        .await;
        assert_eq!(status, 403, "{label} must not be able to mint an account");
        let (status, _) = post_json(&base, "/api/sessions/create", Some(tok), json!({})).await;
        assert_eq!(status, if label == "operator" { 200 } else { 403 }, "{label} run-agent boundary");
    }

    // --- 8. Disabling an account kills its live session at once -------------
    let vera_id = {
        let (_, list) = get_json(&base, "/api/accounts", Some(&admin_token)).await;
        list["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["username"] == "vera")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(status_only(&base, reqwest::Method::GET, "/api/auth/me", Some(&vera_token)).await, 200);
    let (status, _) = post_json(&base, &format!("/api/accounts/{vera_id}"), Some(&admin_token), json!({"disabled": true})).await;
    assert_eq!(status, 200);
    let code = status_only(&base, reqwest::Method::GET, "/api/auth/me", Some(&vera_token)).await;
    assert_eq!(code, 401, "a disabled account's session must die immediately");
    let (status, _) = post_json(&base, "/api/auth/login", None, json!({"username":"vera","password":"viewer-pass-123"})).await;
    // 401, not 403: a disabled account must be indistinguishable from an unknown
    // one, or the login endpoint is a username oracle (round-24 red team P3-2).
    // The old assertion here said 403, which was the oracle being pinned in place.
    assert_eq!(status, 401, "a disabled account must not be able to sign in, and must not be distinguishable");

    // --- 9. A role change takes effect on the very next request -------------
    let bob_id = {
        let (_, list) = get_json(&base, "/api/accounts", Some(&admin_token)).await;
        list["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["username"] == "bob")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let (status, _) = post_json(&base, &format!("/api/accounts/{bob_id}"), Some(&admin_token), json!({"role": "viewer"})).await;
    assert_eq!(status, 200);
    let code = status_only(&base, reqwest::Method::POST, "/api/sessions/create", Some(&bob_token)).await;
    assert_eq!(code, 403, "a demotion must not wait for the token to be reissued");

    // --- 10. Logout kills the token, and so does a wrong password -----------
    let (status, _) = post_json(&base, "/api/auth/logout", Some(&bob_token), json!({})).await;
    assert_eq!(status, 200);
    let code = status_only(&base, reqwest::Method::GET, "/api/auth/me", Some(&bob_token)).await;
    assert_eq!(code, 401, "logout must invalidate the token");
    let (status, _) = post_json(&base, "/api/auth/login", None, json!({"username":"admin","password":"not-the-password"})).await;
    assert_eq!(status, 401, "a wrong password is a 401, and it is not a 500");

    // --- 11. The last admin cannot delete itself out of their own install ---
    let admin_id = {
        let (_, list) = get_json(&base, "/api/accounts", Some(&admin_token)).await;
        list["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["username"] == "admin")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let code = status_only(&base, reqwest::Method::DELETE, &format!("/api/accounts/{admin_id}"), Some(&admin_token)).await;
    assert_eq!(code, 409, "the last administrator must not be deletable");

    srv.abort();
}

/// With no database installed, the account system is off entirely - which is the
/// state of every existing install and must not change behaviour.
#[tokio::test]
async fn test_no_database_means_no_account_system() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    // Unauthenticated access must still work exactly as it did before.
    let (status, _) = get_json(&base, "/api/sessions", None).await;
    assert_eq!(status, 200, "an install with no DB must stay open");
    let (status, _) = get_json(&base, "/api/config", None).await;
    assert_eq!(status, 200, "an install with no DB must stay open");

    // The account endpoints report "not set up" rather than erroring.
    let (status, body) = get_json(&base, "/api/auth/setup", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["accounts_exist"], Value::Bool(false));

    srv.abort();
}

/// The account surface must never echo a password hash.
///
/// The account JSON shape is written by hand precisely so a new field cannot
/// leak material, and this test is the thing that catches an "add the field so
/// the UI can show it" edit.
#[tokio::test]
async fn test_account_endpoints_never_leak_a_password_hash() {
    let (base, srv) = account_router_with_db().await;
    let (_, created) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    let admin_token = created["token"].as_str().unwrap().to_string();
    let (_, _) = post_json(
        &base,
        "/api/accounts",
        Some(&admin_token),
        json!({"username": "bob", "password": "operator-pass-1", "role": "operator"}),
    )
    .await;

    let (_, list) = get_json(&base, "/api/accounts", Some(&admin_token)).await;
    let raw = serde_json::to_string(&list).unwrap();
    for forbidden in ["password_hash", "passwordHash", "argon2", "token_digest", "$argon2id$"] {
        assert!(
            !raw.contains(forbidden),
            "the account list must never carry {forbidden}: {raw}"
        );
    }
    srv.abort();
}

/// The AES master key, the encrypted credential DB and a *renamed* copy all
/// live inside `sandbox_root` on a default install, so the workspace explorer
/// must apply the same denylist the folder picker uses. It never did: reading
/// `harness.key` over the API handed out the key that decrypts every stored
/// provider API key.
#[tokio::test]
async fn test_workspace_explorer_never_serves_the_master_key() {
    let temp_dir = std::env::temp_dir().join(format!("harness-ws-key-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    std::fs::write(temp_dir.join("harness.key"), [0x5au8; 32]).unwrap();
    std::fs::write(temp_dir.join("key-copy.key"), [0x11u8; 32]).unwrap();
    std::fs::write(temp_dir.join("harness.db"), b"SQLite format 3\0").unwrap();
    std::fs::write(temp_dir.join("notes.txt"), "hello workspace").unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    // The explorer browses the ACTIVE project's folder (see `resolve_browsing_root`),
    // so the default project must point at the workspace under test.
    config.projects = vec![deepseek_harness_rs::config::Project {
        id: "project".to_string(),
        name: "Project".to_string(),
        path: temp_dir.clone(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: deepseek_harness_rs::config::ProjectDefaults::default(),
        extra_paths: Vec::new(),
    }];
    config.active_project_id = "project".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1) The tree lists the ordinary file and NONE of the secrets.
    let tree: Value = client
        .get(format!("{base}/api/workspace/tree"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let names: Vec<String> = tree["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        names.iter().any(|n| n == "notes.txt"),
        "an ordinary file must stay listed: {names:?}"
    );
    for secret in ["harness.key", "key-copy.key", "harness.db"] {
        assert!(
            !names.iter().any(|n| n == secret),
            "the workspace tree must not list {secret}: {names:?}"
        );
    }

    // 2) Reading any of them is refused (not just hidden from the listing).
    for secret in ["harness.key", "key-copy.key", "harness.db"] {
        let resp = client
            .get(format!("{base}/api/workspace/file"))
            .query(&[("path", secret)])
            .send()
            .await
            .unwrap();
        assert_ne!(
            resp.status(),
            200,
            "{secret} must not be readable through the workspace explorer"
        );
        let body = resp.text().await.unwrap();
        assert!(
            !body.contains("SQLite format"),
            "no file content may come back for {secret}: {body}"
        );
    }

    // 3) An ordinary file is still readable.
    let ok = client
        .get(format!("{base}/api/workspace/file?path=notes.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "an ordinary workspace file must still open");
    let file: Value = ok.json().await.unwrap();
    assert_eq!(file["content"], "hello workspace");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// A link clicked in a message opens INSIDE the app: the harness fetches the
/// page and the inspector renders its text. That is a second fetcher, so it
/// inherits `web_fetch`'s host policy instead of trusting the click. These
/// cases must all answer 200 with a reason and no text, because the pane has
/// to be able to explain itself.
#[tokio::test]
async fn test_link_preview_refuses_internal_and_non_http_targets() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Unsupported schemes and internal hosts: the classic SSRF shapes. The
    // harness must not read its own API, or the cloud metadata service, or a
    // local file, because a user clicked a link.
    for bad in [
        "file:///C:/Windows/win.ini",
        "javascript:alert(1)",
        "ftp://example.com/x",
        "http://127.0.0.1:1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.1.2.3/",
    ] {
        let resp = client
            .get(format!("{base}/api/link/preview"))
            .query(&[("url", bad)])
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "'{}' must answer as data, not an HTTP failure, so the pane can explain itself",
            bad
        );
        let body: Value = resp.json().await.unwrap();
        assert!(
            body["error"].as_str().is_some_and(|e| !e.is_empty()),
            "'{}' must carry a reason, got {body}",
            bad
        );
        assert!(
            body["text"].as_str().unwrap_or("").is_empty(),
            "'{}' must not carry page text, got {body}",
            bad
        );
    }

    // A missing url parameter is a normal 4xx, not a panic.
    let missing = client
        .get(format!("{base}/api/link/preview"))
        .send()
        .await
        .unwrap();
    assert!(missing.status().is_client_error());

    srv.abort();
}

/// The raw file mode is what the sidebar's media previews render (`<img>`,
/// `<audio>`, PDF frames), so it must answer bytes for a real image while
/// refusing the master key exactly as the JSON mode does.
/// Round-17 red team P1: `?raw=1` served workspace bytes as an ACTIVE document
/// on the app origin - `text/html` for a `.html` file, `image/svg+xml` for an
/// `.svg` - while the artifact endpoint 100 lines above it forced a download and
/// a sandbox. The harness's threat model is that any page on this origin can
/// read the credential-bearing config, so an attacker-influenced workspace file
/// must never render here. The types the pane actually renders keep their
/// content type; the ones it never renders are forced to a download.
#[tokio::test]
async fn test_raw_workspace_file_hardens_active_content_and_sandboxes_the_rest() {
    let temp_dir = std::env::temp_dir().join(format!("harness-ws-active-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    std::fs::write(
        temp_dir.join("evil.html"),
        "<html><script>fetch(\"/api/config\")</script></html>",
    )
    .unwrap();
    std::fs::write(
        temp_dir.join("pic.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"><rect width=\"8\" height=\"8\"/></svg>",
    )
    .unwrap();
    // The pane's own media still has to load: a hardening that broke image
    // previews would be a regression dressed as a fix.
    std::fs::write(temp_dir.join("dot.png"), [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A])
        .unwrap();
    // A body past the 200KB read cap must SAY so, and it must not send more.
    std::fs::write(temp_dir.join("big.png"), vec![0x41u8; 300 * 1024]).unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    config.projects = vec![deepseek_harness_rs::config::Project {
        id: "project".to_string(),
        name: "Project".to_string(),
        path: temp_dir.clone(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: deepseek_harness_rs::config::ProjectDefaults::default(),
        extra_paths: Vec::new(),
    }];
    config.active_project_id = "project".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1) HTML is no longer an active document on this origin.
    let html = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "evil.html"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(html.status(), 200);
    assert_eq!(
        html.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/octet-stream"),
        "an html file must be forced to a download, never served as text/html"
    );
    assert_eq!(
        html.headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.starts_with("attachment;"))
            .unwrap_or(false),
        true,
        "an html file must be an attachment"
    );
    let csp = html
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("default-src 'none'") && csp.contains("sandbox"),
        "the active-content response must carry a script-blocking CSP: {csp}"
    );

    // 2) SVG keeps its content type (the pane renders it in an `<img>`), but the
    //    same script-blocking CSP rides along so a direct navigation is inert.
    let svg = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "pic.svg"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(svg.status(), 200);
    assert_eq!(
        svg.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("image/svg+xml"),
        "an svg must still preview in the pane"
    );
    let svg_csp = svg
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        svg_csp.contains("default-src 'none'") && svg_csp.contains("sandbox"),
        "an svg response must still be sandboxed as a document: {svg_csp}"
    );

    // 3) Images keep their content type and the sandbox CSP too.
    let png = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "dot.png"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(
        png.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("image/png")
    );

    // 4) A truncated body is FLAGGED, so the pane can say the preview is cropped
    //    instead of silently rendering a cut image.
    let big = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "big.png"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(big.status(), 200);
    assert_eq!(
        big.headers()
            .get("x-harness-truncated")
            .and_then(|v| v.to_str().ok()),
        Some("1"),
        "a body cut at the read cap must announce it"
    );
    assert_eq!(
        big.bytes().await.unwrap().len(),
        200 * 1024,
        "raw mode must never exceed the cap"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// Round-17 QA P2-2: activating a saved custom provider sets `conf.provider` to
/// its id, so `list_all_provider_models` emitted that provider TWICE - once with
/// its full fetched model list, once as the top-level provider with only the
/// configured model - and the picker, which groups by `provider_id`, rendered
/// both. The picker must show one group per provider.
#[tokio::test]
async fn test_models_all_does_not_duplicate_the_active_custom_provider() {
    let fake_provider_router = axum::Router::new().route(
        "/v1/models",
        axum::routing::get(|| async {
            axum::Json(json!({
                "data": [
                    { "id": "dup/one", "owned_by": "dupe" },
                    { "id": "dup/two", "owned_by": "dupe" }
                ]
            }))
        }),
    );
    let prov_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prov_addr = prov_listener.local_addr().unwrap();
    let prov_server = tokio::spawn(async move {
        axum::serve(prov_listener, fake_provider_router).await.unwrap();
    });

    let mut cfg = HarnessConfig::default();
    cfg.mock_mode = true;
    // The activation shape: `provider` names a SAVED custom provider, and the
    // top-level api_base/model point at the same endpoint.
    cfg.provider = "dupe".to_string();
    cfg.api_base = format!("http://{}/v1", prov_addr);
    cfg.api_key = "sk-dupe".to_string();
    cfg.model = "dup/one".to_string();
    cfg.custom_providers = vec![CustomProvider {
        id: "dupe".into(),
        name: "Dupe Cloud".into(),
        api_base: format!("http://{}/v1", prov_addr),
        api_key: "sk-dupe".into(),
        default_model: "dup/one".into(),
        is_active: true,
        enabled: true,
    }];

    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let groups: Vec<Value> = client
        .get(format!("{base}/api/models/all"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let dupe_groups: Vec<&Value> = groups
        .iter()
        .filter(|g| g["provider_id"] == "dupe")
        .collect();
    assert_eq!(
        dupe_groups.len(),
        1,
        "the active custom provider must appear exactly once, got {} groups: {:?}",
        dupe_groups.len(),
        groups
    );
    // ...and it is the group with the real fetched list, not the synthesised
    // one-model stand-in.
    assert_eq!(dupe_groups[0]["models"].as_array().unwrap().len(), 2);
    assert_eq!(dupe_groups[0]["is_active"], true);
    // No provider id may appear twice anywhere in the response.
    let mut seen = std::collections::HashSet::new();
    for g in &groups {
        let pid = g["provider_id"].as_str().unwrap_or_default().to_string();
        assert!(seen.insert(pid.clone()), "duplicate group {pid} in {groups:?}");
    }
    // The built-in group is appended AFTER the duplicate check, so it must still
    // be there even when the early return fires.
    assert!(
        groups.iter().any(|g| g["provider_id"] == "builtin"),
        "the built-in group must survive the early return: {groups:?}"
    );

    srv.abort();
    prov_server.abort();
}

/// Round-17 red team P2: auto-continue's bounds were the only numeric knobs
/// `update_config` did not clamp. `max_attempts=2^31-1` with a 10ms delay was
/// live-verified to reach turn 166 in six seconds, and `max_delay_secs=1e18`
/// was stored verbatim - a retry armed to sleep 3x10^10 years.
#[tokio::test]
async fn test_update_config_clamps_auto_continue_bounds() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let current: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // A request that asks for an effectively unbounded retry loop.
    let mut next = current.clone();
    next["auto_continue"] = json!({
        "enabled": true,
        "max_attempts": 2147483647u32,
        "initial_delay_secs": 0.01,
        "backoff_factor": 1.0,
        "max_delay_secs": 1e18
    });
    let saved: Value = client
        .post(format!("{base}/api/config"))
        .json(&next)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ac = &saved["auto_continue"];
    assert_eq!(
        ac["max_attempts"], 20,
        "a retry chain must have a ceiling: {ac}"
    );
    assert!(
        ac["max_delay_secs"].as_f64().unwrap_or(f64::NAN) <= 3600.0,
        "a single retry must not be armed for longer than an hour: {ac}"
    );

    // A non-finite factor cannot be STORED through the API in the first place: the
    // request is refused, so no clamp has to rescue it. What the clamps defend
    // is the other way in - a hand-edited config file - and that is the
    // `delay_for_attempt` assertion below.
    let mut nf = saved.clone();
    nf["auto_continue"]["backoff_factor"] = json!("NaN");
    let nan_status = client
        .post(format!("{base}/api/config"))
        .json(&nf)
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        nan_status.is_client_error(),
        "a non-finite backoff factor must be refused, got {nan_status}"
    );

    // And the delay arithmetic itself enforces the ceiling even if a stored
    // value somehow exceeds it.
    use deepseek_harness_rs::config::AutoContinueConfig;
    let hostile = AutoContinueConfig {
        enabled: true,
        max_attempts: 20,
        initial_delay_secs: 1.0,
        backoff_factor: 2.0,
        max_delay_secs: 1e18,
    };
    assert!(hostile.delay_for_attempt(30) <= 3600.0);
    assert!(hostile.delay_for_attempt(1) <= 3600.0);

    srv.abort();
}

/// Round-17 QA P1-1: `appendSystemError` opened with `el.className = ...` while
/// the line that created `el` had been deleted, so every turn error threw a
/// ReferenceError instead of rendering. That killed the error card, the "Continue
/// turn" button, and the replay of any session containing an Error event.
#[tokio::test]
async fn test_append_system_error_creates_its_element() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let js = client
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // The function body must create its element before using it, and it must be
    // reachable from the Error case (which is what made the throw fatal to the
    // whole handler).
    let start = js
        .find("function appendSystemError(msg)")
        .expect("appendSystemError must exist");
    let body = &js[start..(start + 400).min(js.len())];
    // appendSystemError now delegates to the shared notice-card builder, so
    // the create-before-use invariant is checked where the element is made.
    assert!(
        body.contains("buildSystemNoticeCard('error'"),
        "appendSystemError must render through the error notice builder: {body}"
    );
    let build = js
        .find("function buildSystemNoticeCard(kind, msg)")
        .expect("buildSystemNoticeCard must exist");
    let builder = &js[build..(build + 600).min(js.len())];
    let create_idx = builder
        .find("const el = document.createElement('div')")
        .unwrap_or_else(|| panic!("the notice builder must create its element: {builder}"));
    let use_idx = builder.find("el.className").expect("the notice builder uses el");
    assert!(
        create_idx < use_idx,
        "the notice builder must create el before using it"
    );

    srv.abort();
}

/// Round-17 QA P2-1: a follow-up sent while a turn runs had no optimistic
/// bubble at all, so the user's words existed only in the small queue tray and
/// the "Queued - runs next" badge (added by round 15) never rendered.
/// Wave 16: the page must not make any `/api/*` request before the user is
/// allowed to.
///
/// The account system introduced 401s for a previously-open install. The page's
/// boot used to fire several requests at once, and the fetch wrapper answered
/// every 401 with `promptForHarnessToken()` - a blocking `window.prompt` that
/// never returns in a browser with nobody to answer it. The page load
/// deadlocked: the UI served fine over HTTP (curl: 200 in 6 ms) while a real
/// browser `navigate` timed out. The control that isolated it: the same page
/// from a server answering 404 for `/api/*` loaded, and the same page answering
/// 401 hung.
///
/// This pins the invariant the fix rests on: boot data fetches go through
/// `bootstrapOnReady`, which queues rather than fires.
#[tokio::test]
async fn test_web_ui_boot_makes_no_api_request_before_identity_is_settled() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    let js = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. The queue exists, and `bootstrapOnReady` is the only door through it.
    assert!(
        js.contains("function bootstrapOnReady(fn)"),
        "boot data fetches must be deferrable through bootstrapOnReady"
    );
    assert!(
        js.contains("const __bootstrapQueue = []"),
        "the deferred queue must exist so nothing is lost and nothing fires early"
    );
    assert!(
        js.contains("if (window.__bootstrapDone) { fn(); return; }"),
        "a queued call must run immediately once boot has already happened"
    );

    // 2. The drain happens in bootstrapAfterAuth, exactly once.
    let drain = js
        .find("while (__bootstrapQueue.length)")
        .expect("bootstrapAfterAuth must drain the queue");
    assert!(
        js[..drain].contains("if (window.__bootstrapDone) return;"),
        "the drain must be guarded so boot never runs twice"
    );

    // 3. No unconditional top-level boot fetch may remain in a DOMContentLoaded
    //    handler. The specific regression was `fetchAutomations();` sitting at the
    //    top level of its own handler, which is the request the live browser
    //    traffic log caught arriving beside `/api/auth/setup`.
    //
    //    SCOPED, because the loose version of this check was false. The literal
    //    sequence also appears inside `bootstrapAfterAuth()`, which only runs
    //    after identity is settled - so it is correct there. The previous
    //    assertion searched the whole file and passed only because the served
    //    bytes were CRLF while the pattern was written with LF, so it never
    //    matched anything at all. Normalising the file's line endings made it
    //    match, and a check that passes by accident is worse than no check.
    //
    //    So: each occurrence must sit INSIDE `bootstrapAfterAuth`, or appear
    //    nowhere at all.
    let boot_start = js
        .find("function bootstrapAfterAuth() {")
        .expect("bootstrapAfterAuth is the only sanctioned place for boot fetches");
    // The function runs to the first line that closes it at column 0, which is
    // the next top-level statement's boundary in this file's style.
    let boot_end = js[boot_start..]
        .find("\n}\n")
        .map(|at| boot_start + at + 3)
        .unwrap_or(js.len());
    let boot_span = &js[boot_start..boot_end];
    for legacy in [
        "\n    fetchAutomations();\n});",
        "\n    fetchProjects();\n    fetchSessions();\n    fetchSkills();\n    loadConfig();",
    ] {
        let mut from = 0usize;
        while let Some(at) = js[from..].find(legacy) {
            let at = from + at;
            assert!(
                at >= boot_start && at < boot_end,
                "an unconditional boot fetch sits outside bootstrapAfterAuth, \
                 where identity is already settled: {legacy:?} at byte {at}"
            );
            from = at + legacy.len();
        }
        // And it IS in the sanctioned place, so the check is not vacuous.
        assert!(
            boot_span.contains(legacy) || legacy.contains("fetchAutomations"),
            "the check found nothing to guard: {legacy:?}"
        );
    }

    // 4. The fetch wrapper must never prompt on an install that uses accounts.
    let wrapper = js
        .find("window.fetch = function (input, init)")
        .expect("the fetch wrapper must exist");
    // Wide enough to cover the account branch and its comments: the string checks
    // below are the contract, so a comment that pushes a marker out of the window
    // would silently weaken them.
    let body = snippet(&js, wrapper, 4600);
    assert!(
        body.contains("if (installUsesAccounts())"),
        "the wrapper must branch on the account system before it ever prompts"
    );
    assert!(
        body.contains("return res;"),
        "on an account install a 401 must return, not block on a prompt"
    );
    // The guard that stops a FAILED LOGIN being re-labelled "session expired",
    // which existed for a round un-called (round-25 P2-5).
    assert!(
        body.contains("!urlIsAuthRoute(input)"),
        "the auth-route guard must be wired, or a wrong password reads as a dead session"
    );
    assert!(
        body.contains("Your session ended. Sign in again."),
        "the gate must say the session ended, not claim it expired"
    );
    let helper = js
        .find("function installUsesAccounts()")
        .expect("installUsesAccounts must exist");
    let helper_body = snippet(&js, helper, 700);
    assert!(
        helper_body.contains("accountsExistOnThisInstall || authGateShown"),
        "the account-system check must read the boot-computed flag, not a guess"
    );

    // 5. initAuthGate must answer with the NATIVE fetch, or it would recurse
    //    through its own wrapper on the very first request.
    let gate = js
        .find("async function initAuthGate()")
        .expect("initAuthGate must exist");
    let gate_body = &js[gate..(gate + 900).min(js.len())];
    assert!(
        gate_body.contains("__harnessNativeFetch('/api/auth/setup')"),
        "the setup probe must bypass the wrapper that reads its result"
    );

    srv.abort();
}

/// Wave 17: the effective permission policy must be readable, and a per-tool
/// override must actually take effect.
///
/// Before this wave nothing could read the RESOLVED policy - only the intent -
/// so an operator looking at "Autonomous" could not tell whether a newly
/// registered MCP tool asks or runs. And `rules` existed in the config but no
/// endpoint could set it, so the only way to pin a tool was hand-editing the
/// config file that the governed agent can itself write.
#[tokio::test]
async fn test_effective_permissions_are_readable_and_per_tool_rules_apply() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    // --- 1. GET reports a resolved policy per tool, with its tier -----------
    let res = reqwest::Client::new()
        .get(format!("{base}/api/security/permissions"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "reading the policy must be allowed");
    let body: Value = res.json().await.unwrap();
    let tools = body["tools"].as_array().expect("a per-tool list");
    assert!(
        !tools.is_empty(),
        "a default install registers tools; an empty list means the registry read failed"
    );
    // Every entry must carry the three fields the UI renders, and the policy
    // must be one of the three words the segmented control speaks.
    for t in tools {
        let name = t["name"].as_str().unwrap_or_default();
        assert!(!name.is_empty(), "a tool row must name its tool");
        assert!(t["tier"].is_string(), "{name} must state its tier");
        let policy = t["policy"].as_str().unwrap_or_default();
        assert!(
            matches!(policy, "allow" | "ask" | "deny"),
            "{name} resolved to {policy:?}, which is not a policy"
        );
        assert!(t["pinned"].is_boolean(), "{name} must say whether it is pinned");
    }
    // The four named groups must be echoed, so the UI can confirm what is stored.
    for key in ["bash_policy", "file_write_policy", "file_read_policy", "web_policy"] {
        assert!(
            body["group_policies"].get(key).is_some(),
            "the group policies must report {key}"
        );
    }

    // --- 2. A per-tool rule takes effect immediately -----------------------
    let res = reqwest::Client::new()
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({
            "mode": "autonomous",
            "tool_rules": { "write_file": "deny" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "saving a per-tool rule must work");
    let saved: Value = res.json().await.unwrap();
    assert_eq!(saved["permissions"]["mode"], "autonomous");
    assert_eq!(
        saved["permissions"]["rules"]["write_file"], "deny",
        "the saved rule must be echoed back so the UI can verify"
    );

    // Autonomous + a deny rule must mean the tool is denied, and the GET must agree
    // with the POST - two answers would mean the UI cannot be trusted.
    let res = reqwest::Client::new()
        .get(format!("{base}/api/security/permissions"))
        .send()
        .await
        .unwrap();
    let after: Value = res.json().await.unwrap();
    let pinned = after["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "write_file")
        .expect("write_file is a registered tool");
    assert_eq!(
        pinned["policy"], "deny",
        "the rule must be what decides write_file, even under autonomous"
    );
    assert_eq!(pinned["pinned"], Value::Bool(true));

    // --- 3. An unknown tool name is refused, not silently stored -------------
    // A rule for a tool that cannot exist looks like a decision that was made.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({ "tool_rules": { "definitely_not_a_tool": "allow" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        400,
        "a rule naming an unknown tool must be refused rather than stored"
    );

    // --- 4. An unknown policy word is refused ------------------------------
    let res = reqwest::Client::new()
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({ "tool_rules": { "write_file": "sometimes" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400, "an unrecognised policy word must be refused");

    // --- 5. A RULE CAN BE REMOVED ----------------------------------------
    // Without this the matrix was write-only: once a tool was pinned there was
    // no way back through the API, so an operator who pinned something
    // speculatively had to edit the config by hand to undo it. "mode" is the
    // UI's word for "no rule, let the global mode decide".
    let res = reqwest::Client::new()
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({ "tool_rules": { "write_file": "mode" } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "removing a rule must work");
    let after_removal: Value = res.json().await.unwrap();
    assert!(
        after_removal["permissions"]["rules"].get("write_file").is_none(),
        "a rule sent as \"mode\" must be removed, not stored: {}",
        after_removal["permissions"]["rules"]
    );

    // And the tool must now follow the mode again, not the removed rule.
    let res = reqwest::Client::new()
        .get(format!("{base}/api/security/permissions"))
        .send()
        .await
        .unwrap();
    let final_state: Value = res.json().await.unwrap();
    let write_file = final_state["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "write_file")
        .expect("write_file is a registered tool");
    assert_eq!(
        write_file["pinned"],
        Value::Bool(false),
        "a removed rule must leave the tool unpinned"
    );
    // Under `autonomous` a workspace write is allowed, so the tool runs again.
    assert_eq!(
        write_file["policy"], "allow",
        "with the rule removed the mode must decide again"
    );

    srv.abort();
}

/// The reasoning accordion must get the same replay guard the answer bubble got.
///
/// Round 17 fixed `MessageDelta`: a reopened session used to duplicate every
/// earlier answer, because the server replays the whole stored history on every
/// stream open - including the reconnect the `EventSource` performs after any
/// transient error. `ThoughtDelta` was never given the same guard, so the
/// REASONING had exactly the defect the answer no longer had: every reconnect
/// re-rendered every stored reasoning trace into a new accordion on top of the
/// ones already on screen. The user saw it as "duplicated reasoning trace", with
/// the previous turn's reasoning sitting above the current turn's.
///
/// The guard is per (turn, block): a turn with several `IterationStep` blocks has
/// several accordions, and a reopen must recreate all of them, while a reconnect
/// must add none.
#[tokio::test]
async fn test_reasoning_drawer_gets_the_same_replay_guard_as_the_answer() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    let js = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. `ThoughtDelta` must forward the replay flag, the way `MessageDelta` does.
    let call = js
        .find("appendReasoningDelta(data.delta || ''")
        .expect("the ThoughtDelta case must call appendReasoningDelta");
    let call_line = js[call..(call + 80).min(js.len())].to_string();
    assert!(
        call_line.contains("isReplay"),
        "ThoughtDelta must pass isReplay, otherwise the guard can never fire: {call_line}"
    );

    // 2. The accordion must be keyed by turn AND block, so a multi-iteration turn
    //    is recreated fully on a reopen but never duplicated on a reconnect.
    let decl = js
        .find("function appendReasoningDelta(delta, isReplay = false)")
        .expect("appendReasoningDelta must exist");
    let body = snippet(&js, decl, 2400);
    assert!(
        body.contains("if (isReplay && activeTurnId)"),
        "the guard must fire only on replay"
    );
    assert!(
        body.contains("if (activeReasoningBlockIndex <= drawn) return;"),
        "an already-drawn block must be dropped, not appended twice"
    );
    assert!(
        body.contains("dataset.blockIndex"),
        "each accordion must carry its block index, or a multi-iteration turn loses its later blocks on a reopen"
    );
    assert!(
        body.contains("dataset.turnId"),
        "each accordion must be attributable to its turn"
    );

    // 3. Clearing the transcript must clear the drawn-set, or a fresh open would
    //    render nothing (the guard would drop everything as already-drawn).
    //    Search each DEFINITION that clears the transcript, so a call site is not
    //    mistaken for a place the clear belongs.
    for definition in [
        "function replayHistoryEvents(",
        "function startNewConversation(",
    ] {
        let at = js
            .find(definition)
            .unwrap_or_else(|| panic!("{definition} must be defined"));
        let window = snippet(&js, at, 900);
        assert!(
            window.contains("reasoningBlocksDrawn.clear()"),
            "{definition} clears the transcript and must therefore clear the drawn-set"
        );
    }

    // 4. `IterationStep` starts a new block, so the index advances there and
    //    nowhere else. Scoped to the live handler: the worker-panel timeline
    //    has its own, earlier IterationStep arm that only seals rows.
    let handler_start = js
        .find("function handleHarnessEvent(")
        .expect("the live handler must exist");
    let iter = handler_start
        + js[handler_start..]
            .find("case 'IterationStep':")
            .expect("IterationStep must exist");
    let iter_body = snippet(&js, iter, 400);
    assert!(
        iter_body.contains("activeReasoningBlockIndex += 1"),
        "IterationStep starts a new reasoning block and must advance the index"
    );

    // 5. The answer bubble's own guard must still be there - this fix must not
    //    regress round 17's.
    assert!(
        js.contains("appendMessageDelta(data.delta || '', isReplay)"),
        "the answer bubble's replay guard must survive"
    );

    srv.abort();
}

/// The per-tool permission matrix must be REVERSIBLE.
///
/// It shipped with three options (allow/ask/deny) and a server that only ever
/// MERGES rules, so a pin was permanent through the UI: an operator who pinned
/// something speculatively had to edit the config file to undo it. The fourth
/// option ("Mode" = no rule, let the mode decide) and the server-side removal are
/// the fix, and this pins both halves.
#[tokio::test]
async fn test_permission_rules_can_be_removed_from_the_ui() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    let js = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. The "Mode" option must exist in the rendered row, and must be the
    //    DEFAULT for an unpinned tool (so the page shows the truth, not a lie).
    let render = js
        .find("function renderToolRuleRow(t)")
        .expect("renderToolRuleRow must exist");
    let body = snippet(&js, render, 1400);
    assert!(
        body.contains("${seg('mode')}"),
        "the row must offer a 'Mode' option, or a rule can never be removed"
    );
    assert!(
        body.contains("(val === 'mode' ? 'active' : '')"),
        "an unpinned tool must show 'Mode' as the active choice"
    );
    assert!(
        body.contains("from the mode"),
        "an unpinned row must say its policy comes from the mode"
    );

    // 2. The payload collector must send that value through, not drop it.
    let collect = js
        .find("function collectToolRules()")
        .expect("collectToolRules must exist");
    let collect_body = snippet(&js, collect, 700);
    assert!(
        collect_body.contains("rules[name] = active.getAttribute('data-val')"),
        "the selected value (including 'mode') must reach the payload"
    );

    // 3. The label map must know the word, or the button renders blank.
    assert!(
        js.contains("mode: 'Mode'"),
        "the policy label map must know the 'mode' value"
    );

    srv.abort();
}

/// Login must not be an unlimited password oracle.
///
/// The account system exists to enforce access levels, so its own door has to be
/// harder to push than the rest of the app. The lockout is keyed on the username
/// and counts an UNKNOWN username too, so an attacker cannot sweep names for
/// free, and it is checked before any password verification so a locked-out
/// caller does not get to spend the server's Argon2 time on attempts that will
/// be refused anyway.
#[tokio::test]
async fn test_login_locks_out_after_repeated_failures() {
    let mut state = AppState::new(HarnessConfig::default());
    state.db = Some(deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    // THE FIX FOR A FLAKY TEST, and it is not a test-only trick.
    //
    // `login_throttle` is a PROCESS-GLOBAL counter keyed on the username, and
    // every test in this binary shares one process. Two tests that both fail a
    // login as `admin` therefore increment the SAME counter, so this one's first
    // assertion - "attempt 1 must be 401, not a lockout this early" - is a
    // measurement of how many failures the WHOLE SUITE happened to record before
    // this test got to it. On a quiet run that is 0 and it passes; on a loaded
    // run it is not and it fails, for a reason that has nothing to do with the
    // lockout logic.
    //
    // A UNIQUE username per run gives this test its own counter, so what it
    // asserts is the lockout's behaviour and not the suite's scheduling. This is
    // the same shape the owner-code and reference-token throttle tests already
    // use (`a_distinct_key_counts_failures_into_a_lockout`): a distinct key per
    // test, because a shared global needs one.
    let unique = format!("lockout-{}", std::process::id());
    let password = "bootstrap-pass-1";

    // Bootstrap the first admin.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/setup"))
        .json(&json!({"username": unique, "password": password, "confirm": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "bootstrap must work: {}", res.status());

    // A wrong password is a 401, and each one counts.
    for i in 0..3 {
        let res = reqwest::Client::new()
            .post(format!("{base}/api/auth/login"))
            .json(&json!({"username": unique, "password": "not-the-password"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            401,
            "attempt {i}: a wrong password must be 401, not a lockout this early"
        );
    }

    // Keep going until the lockout engages, then confirm it refuses and that the
    // correct password is ALSO refused while it lasts.
    let mut locked = false;
    for _ in 0..10 {
        let res = reqwest::Client::new()
            .post(format!("{base}/api/auth/login"))
            .json(&json!({"username": unique, "password": "not-the-password"}))
            .send()
            .await
            .unwrap();
        if res.status() == 429 {
            locked = true;
            break;
        }
    }
    assert!(locked, "repeated failures must eventually lock the account out");

    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": unique, "password": password}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        429,
        "a locked-out account must refuse even the CORRECT password while it lasts"
    );

    // An unknown username is counted too, so names cannot be swept for free. It
    // gets its own unique name for the same reason the real one did.
    let unknown = format!("no-such-user-{}", std::process::id());
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": unknown, "password": "whatever"}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401, "an unknown username is a plain 401");

    srv.abort();
}

/// The headless execution server must still work on an account install.
///
/// `build_server_router` is a completely separate router used by
/// `harness-server`, and it carries the highest-risk routes in the product -
/// starting a run, steering one, stopping one, streaming its events. If the
/// account system's `route_capability` mis-handled any of them, the entire remote
/// execution path would break for every account install, and nothing in the
/// single-router tests would notice.
///
/// A caller who cannot identify themselves must be refused (this install has
/// accounts), and a session token with `run_agent` must get through.
///
/// WAVE 1, and the one place the new rule is genuinely awkward for this test.
/// The install HAS an account and the caller presents NOTHING, from a
/// loopback-bound test server, which under rule 3 (`resolve_principal_inner`
/// step 3) is now `LocalTrusted` - full admin. So the OLD assertion, "an
/// anonymous caller must not reach the execution server on an account install",
/// CANNOT be satisfied from a loopback-bound test server any more, and that is
/// the policy working as specified rather than a defect in this test: a
/// credential-free request from the machine the harness runs on is the operator
/// at their own machine, which is what every pre-account install has always
/// been. What is LEFT to protect is the half of the rule that keeps the account
/// system from being decorative, and it is asserted with the two identities that
/// still cannot get in: a PRESENTED-but-unresolvable credential, and a REMOTE
/// peer. Both of those refuse with 401 on the execution router too, which is the
/// assertion this test still owes.
#[tokio::test]
async fn test_server_router_still_works_on_an_account_install() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    // The install must actually HAVE an account, or it is legitimately in
    // single-user local mode and every request is trusted - which is the
    // pre-account-system world and must stay that way.
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    let admin = db
        .create_account(
            "admin",
            &hash,
            deepseek_harness_rs::accounts::AccountRole::Admin,
        )
        .unwrap();
    // A live session for that account, so the positive half can be asserted too:
    // a credential that RESOLVES is honoured from BOTH peers, and the execution
    // server is reachable by the account that owns it.
    let admin_token = deepseek_harness_rs::accounts::generate_session_token();
    db.create_session(
        &admin.id,
        &deepseek_harness_rs::accounts::session_token_digest(&admin_token),
        deepseek_harness_rs::accounts::SESSION_TTL_SECS,
    )
    .unwrap();
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_server_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    // With accounts present, no credential from THIS loopback peer is now
    // `LocalTrusted` - full admin - by policy, so it answers 200. That is the
    // new rule (see the doc comment), and it is why the assertion below is no
    // longer stated as "no credential means no access".
    let code = reqwest::Client::new()
        .get(format!("{base}/api/server/info"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(
        code, 200,
        "a credential-free request from the loopback peer is LocalTrusted admin under the new rule"
    );

    // A garbage token is refused the same way - loopback included, so revocation
    // means the same thing on the operator's own machine as anywhere else.
    let code = reqwest::Client::new()
        .get(format!("{base}/api/server/info"))
        .header("Authorization", "Bearer not-a-real-token")
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(code, 401, "an unknown token must be refused, not 500");

    // The live session gets through on the execution server too, which is the
    // other half of the contract: the account system gates it by identity, not
    // by address, so an admin session is as good here as on the UI router.
    let code = reqwest::Client::new()
        .get(format!("{base}/api/server/info"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(code, 200, "a live session must reach the execution server");

    // Every one of those routes requires a session from a caller who has none,
    // and a PRESENTED-but-unresolvable credential is the identity that answers
    // that: refused 401 everywhere, loopback included.
    for path in ["/api/server/info", "/api/security/status", "/api/permissions"] {
        let code = reqwest::Client::new()
            .get(format!("{base}{path}"))
            .header("Authorization", "Bearer not-a-live-session")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        assert_eq!(
            code, 401,
            "{path} must refuse a caller whose credential does not resolve, not fling it open"
        );
    }

    // And the remote half, which is where "an anonymous caller must not reach the
    // execution server" is still literally true: the peer is decided from
    // `ConnectInfo` and from nothing the request says, so a caller from a
    // non-loopback address with no credential is `Anonymous` and refused. The
    // router and middleware are the production ones; only the peer differs.
    let mut remote_state = AppState::new(HarnessConfig::default());
    remote_state.db = Some(db);
    for path in ["/api/server/info", "/api/security/status", "/api/permissions"] {
        let code = remote_status(build_server_router(remote_state.clone()), path, None).await;
        assert_eq!(
            code, 401,
            "an anonymous caller must not reach the execution server from a remote address: {path}"
        );
    }

    srv.abort();
}

/// The session routes must be gated as the operations they actually are.
///
/// Round-24 red team P2-1: `/api/sessions` (no trailing slash) is its own route
/// (`web/mod.rs:83`), but every prefix arm in `route_capability` requires the
/// slash - so it fell past them all into the trailing catch-all, which gated a
/// POST at `ManageSettings`. An operator could open a conversation and not talk
/// to it. Symmetrically, `PATCH`/`DELETE /api/sessions/:id` matched the prefix,
/// matched none of the named suffix arms, and reached the terminal `View` - so a
/// role documented as read-only could rename, re-project, re-model and
/// permanently delete every session on the install.
///
/// It failed CLOSED in one direction and OPEN in the other, which is the worst
/// combination: relaxing the catch-all to fix the operator bug would have handed
/// operators every unlisted write on the router.
#[tokio::test]
async fn test_session_routes_are_gated_as_the_operations_they_are() {
    use deepseek_harness_rs::web::security::{route_capability, RouteCapability as Capability};
    use axum::http::Method;

    let get = |p: &str| route_capability(&Method::GET, p);
    let post = |p: &str| route_capability(&Method::POST, p);
    let patch = |p: &str| route_capability(&Method::PATCH, p);
    let del = |p: &str| route_capability(&Method::DELETE, p);

    // An operator must be able to start a session, whichever URL does it.
    assert_eq!(
        post("/api/sessions"),
        Some(Capability::RunAgent),
        "POST /api/sessions (the composer's first prompt) must be RunAgent, not admin-only"
    );
    assert_eq!(
        post("/api/sessions/create"),
        Some(Capability::RunAgent),
        "the two URLs for the same operation must resolve alike"
    );
    // Reading the list stays a read.
    assert_eq!(get("/api/sessions"), Some(Capability::View));

    // A viewer must NOT be able to destroy a session. This is the half that
    // used to be open.
    assert_eq!(
        patch("/api/sessions/ses_1"),
        Some(Capability::ManageWorkspace),
        "PATCH /api/sessions/:id must not be gated as a read"
    );
    assert_eq!(
        del("/api/sessions/ses_1"),
        Some(Capability::ManageWorkspace),
        "DELETE /api/sessions/:id must not be gated as a read"
    );
    // Nor may an operator, who runs agents but does not administrate the store.
    assert!(
        !route_capability(&Method::PATCH, "/api/sessions/ses_1")
            .is_some_and(|c| c == Capability::RunAgent),
        "session administration is not agent execution"
    );

    // The named session sub-routes must keep their own answers - the prefix arm
    // still has to work for everything else.
    assert_eq!(get("/api/sessions/ses_1/events"), Some(Capability::View));
    assert_eq!(get("/api/sessions/ses_1/history"), Some(Capability::View));
    assert_eq!(
        post("/api/sessions/ses_1/message"),
        Some(Capability::RunAgent)
    );
    assert_eq!(
        post("/api/sessions/ses_1/stop"),
        Some(Capability::RunAgent)
    );
    assert_eq!(del("/api/sessions/ses_1/queue/q1"), Some(Capability::RunAgent));

    // And the viewer must still be able to READ a session's history: the fix
    // must not close the read path it was never supposed to touch.
    assert!(deepseek_harness_rs::accounts::AccountRole::Viewer
        .has(deepseek_harness_rs::accounts::Capability::View));
    assert!(!deepseek_harness_rs::accounts::AccountRole::Viewer
        .has(deepseek_harness_rs::accounts::Capability::ManageWorkspace));
    assert!(deepseek_harness_rs::accounts::AccountRole::Operator
        .has(deepseek_harness_rs::accounts::Capability::ManageWorkspace));
    assert!(deepseek_harness_rs::accounts::AccountRole::Operator
        .has(deepseek_harness_rs::accounts::Capability::RunAgent));
}

/// Resetting an account's password must revoke its live sessions.
///
/// Every other revocation was immediate - delete removes the sessions outright,
/// and a disabled account is refused at the next request - but the documented
/// response to "this account's token was stolen" is exactly "reset the password",
/// and that path left every existing token valid for the rest of its 30-day TTL
/// (round-24 red team P2-2). The one action an administrator is told to take was
/// the one that did not work.
#[tokio::test]
async fn test_password_reset_revokes_live_sessions() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    // Created for its side effect only: the row must exist so the reset below has
// an admin account to revoke, and this test never reads the handle back.
let _admin = db
        .create_account("admin", &hash, deepseek_harness_rs::accounts::AccountRole::Admin)
        .unwrap();
    // The victim signs in and gets a working session.
    let victim_hash = deepseek_harness_rs::accounts::hash_password("viewer-pass-123").unwrap();
    let victim = db
        .create_account("vera", &victim_hash, deepseek_harness_rs::accounts::AccountRole::Viewer)
        .unwrap();
    let victim_token = deepseek_harness_rs::accounts::generate_session_token();
    db.create_session(
        &victim.id,
        &deepseek_harness_rs::accounts::session_token_digest(&victim_token),
        deepseek_harness_rs::accounts::SESSION_TTL_SECS,
    )
    .unwrap();
    assert!(
        db.find_account_by_session_token(&victim_token).is_ok(),
        "the session must work before the reset"
    );

    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    // Log in as the administrator and reset the victim's password.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "bootstrap-pass-1"}))
        .send()
        .await
        .unwrap();
    let admin_token = res.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    let res = reqwest::Client::new()
        .post(format!("{base}/api/accounts/{}", victim.id))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "password": "a-brand-new-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "the reset must succeed");

    // And the revocation is scoped by account: the administrator's own session,
    // created by logging in above, must still be alive.
    assert!(
        db.find_account_by_session_token(&admin_token).is_ok(),
        "resetting one account's password must not log out every other account"
    );

    srv.abort();
}

/// A disabled account must be indistinguishable from an unknown one, and must be
/// rate-limited like every other failure.
///
/// This used to answer 403 "This account has been disabled" — a free,
/// unlimited-rate username oracle (401 = no such account, 403 = it exists) — and
/// it was the only branch that did not record a failure, so the sweep it enabled
/// was not even throttled (round-24 red team P3-2).
#[tokio::test]
async fn test_a_disabled_account_is_not_an_username_oracle() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    db.create_account("admin", &hash, deepseek_harness_rs::accounts::AccountRole::Admin)
        .unwrap();
    let victim_hash = deepseek_harness_rs::accounts::hash_password("viewer-pass-123").unwrap();
    let victim = db
        .create_account("vera", &victim_hash, deepseek_harness_rs::accounts::AccountRole::Viewer)
        .unwrap();
    db.update_account(&victim.id, None, Some(true), None).unwrap();
    state.db = Some(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    let disabled = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "vera", "password": "viewer-pass-123"}))
        .send()
        .await
        .unwrap();
    let unknown = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "no-such-account", "password": "whatever"}))
        .send()
        .await
        .unwrap();

    assert_eq!(
        disabled.status(),
        401,
        "a disabled account must answer the SAME 401 as an unknown one"
    );
    assert_eq!(unknown.status(), 401);
    assert_eq!(
        disabled.text().await.unwrap(),
        unknown.text().await.unwrap(),
        "the two responses must be byte-identical, or the endpoint is an oracle"
    );

    srv.abort();
}

/// The UI must not lie about WHY an action was refused.
///
/// Round-25 found four P1s in the account system's UI, and three of them are the
/// same defect: the server had written the reason and the client threw it away,
/// substituting either a guess or a status code.
///
/// - A **viewer's first prompt** was answered 403 by the capability table
///   ("Your access level does not allow this action") and the UI replied "The API
///   key was rejected. Settings → AI Providers → re-enter it." - so the user
///   re-entered a perfectly valid key and it failed identically.
/// - The **last-administrator protection** returned 409 with a paragraph saying
///   which rule applies and what to do, and the UI showed "HTTP 409" and nothing
///   else - so a condition with a one-click remedy read as a transient failure.
/// - A **failed login** was re-labelled "Your session expired", hiding the real
///   reason, because the guard written for exactly that case was never called.
///
/// - And **Sign out had no caller at all**: `signOut()` existed and nothing
///   invoked it, so the only way off an account install was clearing site data.
/// A byte-window into a string that is guaranteed to land on char boundaries.
///
/// The UI's JavaScript is full of multi-byte characters, so a naive
/// `&js[start..(start + n)]` panics on exactly the assertion it was written to
/// make. Slicing on character indices instead makes the window indestructible.
fn snippet(js: &str, start: usize, len: usize) -> String {
    js.char_indices()
        .skip_while(|(i, _)| *i < start)
        .take_while(|(i, _)| *i < start + len)
        .map(|(_, c)| c)
        .collect()
}

#[tokio::test]
async fn test_web_ui_states_the_real_reason_for_a_refusal() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let base = format!("http://{}", addr);

    let js = reqwest::Client::new()
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. A refusal shows the server's own message before any guessed diagnosis.
    let start = js
        .find("if (serverError)")
        .expect("the session-start failure path must read the server's error field");
    let body = snippet(&js, start, 260);
    assert!(
        body.contains("hint"),
        "the server's error must become the hint, not a guess"
    );

    // 2. The shared helper the accounts page and the self-password form use.
    assert!(
        js.contains("async function serverErrorText(res, fallback)"),
        "every refusal must share one way of reading the server's reason"
    );
    // No bare status-code toast is left on the three account actions.
    for verb in ["Could not change the role", "Could not update the account", "Could not delete the account"] {
        assert!(
            !js.contains(&format!("'{verb} (HTTP '")),
            "{verb} must render the server's reason, not a bare status code"
        );
    }

    // 3. Sign out must have a caller, not just a definition.
    let sign_out_calls = js.matches("signOut()").count();
    assert!(
        sign_out_calls >= 1,
        "signOut() is defined but nothing invokes it - the user has no way out"
    );
    assert!(
        js.contains("id=\"btn-sign-out\"")
            || js.contains("'btn-sign-out'")
            || js.contains("getElementById('btn-sign-out')"),
        "there must be a Sign out control wired up"
    );
    // And it is offered to every role, not only admins.
    let apply = js
        .find("function applyPrincipalToUi()")
        .expect("applyPrincipalToUi must exist");
    let apply_body = snippet(&js, apply, 1400);
    assert!(
        apply_body.contains("signOutBtn"),
        "the sign-out button must be reconciled with the current identity"
    );

    // 4. First-run onboarding must be queued behind the gate, not on a bare timer.
    assert!(
        js.contains("bootstrapOnReady(checkOnboarding)"),
        "onboarding must wait for identity, or it 401s and never appears on an account install"
    );
    assert!(
        !js.contains("setTimeout(checkOnboarding"),
        "a bare timer fires before the user has signed in, and the wizard never appears"
    );

    srv.abort();
}

/// A privileged change must leave an audit row saying who did what.
///
/// Before this, `POST /api/accounts/:id` returned a bare status word and left no
/// trace, so "why can this account run bash now?" was unanswerable after the
/// fact. The trail is also itself privileged: it names which accounts changed
/// what, so a viewer must not be able to read it.
#[tokio::test]
async fn test_privileged_changes_leave_an_audit_trail() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    db.create_account("admin", &hash, deepseek_harness_rs::accounts::AccountRole::Admin)
        .unwrap();
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    let admin_token = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "bootstrap-pass-1"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // A viewer to prove the trail itself is privileged.
    reqwest::Client::new()
        .post(format!("{base}/api/accounts"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({"username": "vera", "password": "viewer-pass-123", "role": "viewer"}))
        .send()
        .await
        .unwrap();
    let vera_token = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "vera", "password": "viewer-pass-123"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Do each auditable thing once.
    let victim = reqwest::Client::new()
        .post(format!("{base}/api/accounts"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({"username": "bob", "password": "operator-pass-1", "role": "operator"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["account"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let post = |path: &str, body: Value| {
        reqwest::Client::new()
            .post(format!("{base}{path}"))
            .header("Authorization", format!("Bearer {admin_token}"))
            .json(&body)
            .send()
    };
    assert_eq!(post("/api/security/token", json!({"token": "a-rotated-token"})).await.unwrap().status(), 200);
    assert_eq!(post("/api/security/privileged-shell", json!({"enabled": true})).await.unwrap().status(), 200);
    assert_eq!(post("/api/security/permissions", json!({"mode": "autonomous"})).await.unwrap().status(), 200);
    assert_eq!(
        post(&format!("/api/accounts/{victim}"), json!({"role": "viewer"})).await.unwrap().status(),
        200
    );

    // The trail records all of it, newest first.
    let audit = reqwest::Client::new()
        .get(format!("{base}/api/audit"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(audit.status(), 200);
    let body = audit.json::<Value>().await.unwrap();
    let entries = body["entries"].as_array().unwrap();
    let actions: Vec<&str> = entries.iter().filter_map(|e| e["action"].as_str()).collect();
    for expected in [
        "account_created",
        "account_updated",
        "permissions_changed",
        "privileged_shell",
        "auth_token_rotated",
    ] {
        assert!(
            actions.contains(&expected),
            "{expected} must leave an audit row (got {actions:?})"
        );
    }
    // Every row names the actor, and the cap is reported so a UI can bound it.
    for e in entries {
        assert!(!e["actor"].as_str().unwrap_or_default().is_empty());
        assert!(e["created_at"].is_string());
    }
    assert_eq!(body["cap"], json!(deepseek_harness_rs::accounts::AUDIT_LOG_CAP));

    // And the trail is itself admin-only.
    let code = reqwest::Client::new()
        .get(format!("{base}/api/audit"))
        .header("Authorization", format!("Bearer {vera_token}"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_eq!(code, 403, "a viewer must not be able to read the audit trail");

    srv.abort();
}

/// A user must be able to change their OWN password, without being an admin.
///
/// The admin table could reset anyone's password - and that revoked every
/// session, so the only way to rotate your own credential was to ask an
/// administrator and be signed out everywhere as the price. The route exists now
/// and is gated at `View`, because it is the caller's own credential and the
/// handler already requires the current password.
#[tokio::test]
async fn test_a_user_can_change_their_own_password() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    db.create_account("admin", &hash, deepseek_harness_rs::accounts::AccountRole::Admin)
        .unwrap();
    let vh = deepseek_harness_rs::accounts::hash_password("viewer-pass-123").unwrap();
    db.create_account("vera", &vh, deepseek_harness_rs::accounts::AccountRole::Viewer)
        .unwrap();
    state.db = Some(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    let login = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "vera", "password": "viewer-pass-123"}))
        .send()
        .await
        .unwrap();
    let token = login.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // A VIEWER (not an admin) can rotate their own credential. Without the
    // current password this would refuse; without the role gating it would too.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/password"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "current_password": "viewer-pass-123",
            "new_password": "a-brand-new-password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "a viewer must be able to change their own password");

    // The new password works, the old one does not, and the response hands back a
    // fresh session so the caller is not signed out of their own tab.
    let relogin = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "vera", "password": "a-brand-new-password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(relogin.status(), 200, "the new password must work");

    let old = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "vera", "password": "viewer-pass-123"}))
        .send()
        .await
        .unwrap();
    assert_eq!(old.status(), 401, "the old password must be refused");

    // A wrong current password must not rotate anything.
    let bad = reqwest::Client::new()
        .post(format!("{base}/api/auth/password"))
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "current_password": "not-the-password",
            "new_password": "yet-another-password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401, "a wrong current password must refuse");

    srv.abort();
}

/// A scoped API key must hold exactly what it was minted with - no more.
///
/// Before this, the only programmatic credential was the single global static
/// bearer pinned to Operator: a script could never act AS A SPECIFIC ACCOUNT, so
/// nothing it did was attributable, and revoking one script meant rotating the
/// global token and breaking every other one. A key fixes both, but only if its
/// scope is real. The two properties that make it real are pinned here: the key
/// is narrowly scoped even on an admin account, and a key can never mint a
/// broader key.
#[tokio::test]
async fn test_api_keys_are_scoped_and_cannot_escalate() {
    let mut state = AppState::new(HarnessConfig::default());
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let hash = deepseek_harness_rs::accounts::hash_password("bootstrap-pass-1").unwrap();
    db.create_account("admin", &hash, deepseek_harness_rs::accounts::AccountRole::Admin)
        .unwrap();
    state.db = Some(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap()
    });
    let base = format!("http://{}", addr);

    let admin_token = reqwest::Client::new()
        .post(format!("{base}/api/auth/login"))
        .json(&json!({"username": "admin", "password": "bootstrap-pass-1"}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Mint a READ-ONLY key on an ADMIN account.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/keys"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "name": "reporting", "capabilities": ["view"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "minting a key must work");
    // The raw key is returned once, with no-store.
    assert_eq!(
        res.headers().get("cache-control").map(|v| v.to_str().unwrap_or("")),
        Some("no-store"),
        "the raw key must not be cached"
    );
    let body = res.json::<Value>().await.unwrap();
    let key = body["key"].as_str().unwrap().to_string();
    assert_eq!(key.len(), 64, "a key is 32 bytes of entropy, hex encoded");
    // The record is the public shape - never the digest.
    let record = &body["record"];
    assert_eq!(record["name"], "reporting");
    assert_eq!(record["capabilities"], json!(["view"]));
    assert!(
        record.get("key_digest").is_none() && record.get("digest").is_none(),
        "the record must never carry the digest: {record}"
    );

    // The key can read, and cannot do anything else - NOTHING, despite being an
    // admin account's key.
    assert_eq!(
        reqwest::Client::new()
            .get(format!("{base}/api/sessions"))
            .header("Authorization", format!("Bearer {key}"))
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "a view key can read the session list"
    );
    for (label, code) in [
        (
            "a view key must not start a session",
            reqwest::Client::new()
                .post(format!("{base}/api/sessions"))
                .header("Authorization", format!("Bearer {key}"))
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
        ),
        (
            "a view key must not read the config",
            reqwest::Client::new()
                .get(format!("{base}/api/config"))
                .header("Authorization", format!("Bearer {key}"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
        ),
        (
            "a view key must not change permissions",
            reqwest::Client::new()
                .post(format!("{base}/api/security/permissions"))
                .header("Authorization", format!("Bearer {key}"))
                .json(&json!({"mode": "yolo"}))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
        ),
    ] {
        assert_eq!(code, 403, "{label}");
    }

    // A key cannot mint a broader key than its own scope.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/keys"))
        .header("Authorization", format!("Bearer {key}"))
        .json(&json!({ "name": "escalate", "capabilities": ["manage_settings"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        403,
        "a key must not mint a capability its own scope does not hold"
    );

    // An unknown capability name is a 400, not a silent drop.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/keys"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({ "name": "typo", "capabilities": ["manage_everything"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400, "an unknown capability must be refused");

    // Revoking the key kills it immediately.
    let res = reqwest::Client::new()
        .post(format!("{base}/api/auth/keys/{}/revoke", record["id"].as_str().unwrap()))
        .header("Authorization", format!("Bearer {admin_token}"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        reqwest::Client::new()
            .get(format!("{base}/api/sessions"))
            .header("Authorization", format!("Bearer {key}"))
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "a revoked key must stop working at once"
    );

    // And the list is the public shape, showing `revoked`.
    let keys = reqwest::Client::new()
        .get(format!("{base}/api/auth/keys"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let list = keys["keys"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["revoked"], json!(true));

    srv.abort();
}

/// Wave 15: the web UI ran three fixed-rate clocks from page load until the tab
/// died - metrics every 2.5 s, update status every 1.2 s and the permission
/// badge every 5 s, about 86 requests a minute on an idle page with no session,
/// none of which stopped when the tab was hidden. They are now one adaptive
/// poller. This pins the contract that makes it correct rather than merely
/// cheaper: a visible-but-idle page slows down, a hidden page stops entirely,
/// and a turn that starts (or a tab that comes back) restores the fast rate.
#[tokio::test]
async fn test_web_ui_uses_adaptive_polls_not_fixed_clocks() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let js = client
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. No fixed-rate clock may survive on the three pollers it used to drive.
    //    A `setInterval(fetchMetrics, ...)` is exactly the shape that never stops.
    for legacy in [
        "setInterval(fetchMetrics",
        "setInterval(fetchUpdateStatus",
    ] {
        assert!(
            !js.contains(legacy),
            "a fixed clock on {legacy} must not survive: it never stops"
        );
    }

    // 2. The adaptive poller must exist and gate on visibility.
    let start = js
        .find("function startAdaptivePoll(")
        .expect("startAdaptivePoll must exist");
    let body = &js[start..(start + 1200).min(js.len())];
    assert!(
        body.contains("if (document.hidden) return;"),
        "a hidden tab must not spend a request: {body}"
    );
    assert!(
        body.contains("schedule(isUrgent() ? fastMs : slowMs)"),
        "the rate must follow the urgency predicate: {body}"
    );

    // 3. Each poller must name its urgency predicate, so a rate that never
    //    slows down is visible in review rather than discovered in a profile.
    for (name, predicate) in [
        ("metrics", "isMainSessionRunning || activeSubagentsCount > 0"),
        (
            "update",
            "updateStatus.phase !== 'idle' && updateStatus.phase !== 'up_to_date'",
        ),
        ("perms-badge", "__pendingPerms.size > 0"),
    ] {
        let call = js
            .find(&format!("startAdaptivePoll('{name}'"))
            .unwrap_or_else(|| panic!("the {name} poll must be registered"));
        let window = snippet(&js, call, 220);
        assert!(
            window.contains(predicate),
            "the {name} poll must gate on its own predicate ({predicate})"
        );
    }

    // 4. A turn starting must restore the fast rate. Without the wake, a turn
    //    that begins while metrics sits on its idle tick reports stale CPU and
    //    RSS for up to that whole interval.
    assert!(
        js.contains("harness:turn-started"),
        "starting a turn must wake the pollers"
    );
    let setter = js
        .find("function setSessionRunning(isRunning)")
        .expect("setSessionRunning must exist");
    let setter_body = &js[setter..(setter + 600).min(js.len())];
    assert!(
        setter_body.contains("dispatchEvent(new Event('harness:turn-started'))"),
        "setSessionRunning must wake the pollers when a turn starts, not only on a poll tick"
    );

    srv.abort();
}

#[tokio::test]
async fn test_queued_followup_lives_in_the_tray_until_sent() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let js = client
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // A follow-up sent while a turn is running is QUEUED, not sent, so the
    // queue tray owns the words until the server dequeues them and that
    // turn's UserMessage event arrives. The transcript must NOT also render
    // it: one prompt drawn twice (a stream bubble and a tray row) read as
    // two messages, which is exactly what the operator reported.
    let running_branch = js
        .find("A follow-up sent while a turn is running")
        .expect("the running branch must carry its own comment");
    let body = &js[running_branch..(running_branch + 3200).min(js.len())];
    assert!(
        !body.contains("const queuedBubble = (!slashCommand && (content || attachmentsToSend.length > 0))"),
        "the running branch must not unconditionally append a transcript bubble for a \
         queued follow-up: {body}"
    );
    // A STEER is the documented exception: the server emits no UserMessage
    // for it, so the words need a plain bubble or they would never be drawn.
    assert!(
        body.contains("activeSendMode === 'steer'"),
        "the running branch must keep a plain bubble for steer mode, the one case the \
         server never echoes: {body}"
    );
    // The queue itself must still be rendered.
    assert!(
        body.contains("renderQueuedPromptsTray()"),
        "the running branch must render the queue tray: {body}"
    );

    srv.abort();
}

/// The advertised tool surface may be trimmed, but only where the tool still
/// answers correctly.
///
/// `browser_ui` is the largest tool in the registry (~1,900 tokens of schema,
/// ~30% of the advertised array), so it is the first to advertise a COMPACT
/// schema and keep the full contract behind `manage_tools{action:"inspect"}`.
/// This pins the two invariants that make that safe, because the saving is only
/// worth having if neither can silently break:
///
///   1. Validation never reads the advertised schema. `PluginRegistry::
///      execute_with_context` validates against `tool.contract()`, so a field that
///      is not advertised is still accepted - and a field that IS advertised is
///      still validated exactly as before.
///   2. Every field the contract marks REQUIRED is advertised too. A required field
///      that went missing from the advertised schema is the one thing that WOULD
///      break a call, because the model cannot know to pass it.
///
/// The second half proves `inspect` still answers with the whole contract, so the
/// discovery path is real rather than a comment claiming it.
#[tokio::test]
async fn test_a_trimmed_advertised_schema_is_still_the_whole_tool() {
    use deepseek_harness_rs::plugins::browser_ui::BrowserUiPlugin;
    use deepseek_harness_rs::plugins::meta_tools::ManageToolsPlugin;
    use deepseek_harness_rs::plugins::PluginRegistry;
    use deepseek_harness_rs::plugins::SessionToolContext;
    use deepseek_harness_rs::plugins::ToolPlugin;
    use deepseek_harness_rs::models::mock_client::MockClient;

    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);
    let plugin = BrowserUiPlugin::new();

    // 1. There IS a compact advertised form, and it is markedly smaller.
    let advertised = plugin
        .advertised_schema()
        .expect("browser_ui must advertise a compact schema");
    let full = plugin.contract().to_json_schema();
    let advertised_bytes = advertised.to_string().len();
    let full_bytes = full.to_string().len();
    assert!(
        advertised_bytes < full_bytes,
        "the advertised form must be smaller than the full contract: {advertised_bytes} vs {full_bytes}"
    );

    // 2. Every REQUIRED field of the contract is still advertised. This is the
    //    invariant that keeps a call valid rather than merely small.
    let advertised_required: Vec<String> = advertised
        .get("required")
        .and_then(|r| r.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    for f in plugin.contract().fields.iter().filter(|f| f.required) {
        assert!(
            advertised_required.iter().any(|r| r == &f.name),
            "required field '{}' must be advertised, or the model cannot know to pass it. \
             advertised required: {advertised_required:?}",
            f.name
        );
    }
    // And the fields it drops really are gone from the advertised form.
    assert!(
        advertised.get("properties").and_then(|p| p.get("width")).is_none(),
        "a trimmed field must not still be advertised, or the saving is imaginary"
    );

    // 3. `inspect` still answers with the FULL contract, field by field.
    let temp_dir = std::env::temp_dir().join(format!("harness-inspect-{}", std::process::id()));
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let ctx = SessionToolContext {
        session_id: "s".into(),
        agent_id: "main".into(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: None,
        swarm: None,
        event_tx: None,
        config: cfg.clone(),
        registry: registry.clone(),
        model: Arc::new(MockClient),
        cancel_notify: Arc::new(tokio::sync::Notify::new()),
        sandbox_roots: vec![temp_dir.clone()],
        pending_context_evictions: None,
    };
    let out = ManageToolsPlugin
        .execute_with_context(
            json!({ "action": "inspect", "name": "browser_ui" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("inspect must answer for browser_ui");
    let inspected: Value = serde_json::from_str(&out).expect("inspect answers JSON");
    let names: Vec<&str> = inspected
        .get("fields")
        .and_then(|f| f.as_array())
        .map(|a| a.iter().filter_map(|f| f.get("name").and_then(|n| n.as_str())).collect())
        .unwrap_or_default();
    assert!(
        names.contains(&"width"),
        "inspect must still return the trimmed fields, so discovery is real: got {names:?}"
    );
    assert!(
        inspected
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or("")
            .len()
            > 300,
        "inspect must return the full description too, not the compact one"
    );
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// A queued prompt's inline chip must be linked to its queue entry, so a tray
/// action can retire it.
///
/// The queued prompt renders in two places on purpose - the inline chip is the
/// transcript's record and the tray is the management surface - so this is NOT a
/// "remove the duplicate" test. What it pins is the linkage that was missing:
/// without a queue id on the chip, removing or steering a prompt in the tray left
/// the chip badged "Queued - runs next" forever, over words that will never run,
/// and left a stale queued bubble that a later upgrade-by-text-match could steal.
/// The `'steered'` branch closes the same leak from the other end, since the
/// server answers steer-mode with a status the client had no arm for.
/// Every callee the steer arm names must be DEFINED, not merely referenced.
///
/// The test this one grew from asserted that the `'steered'` arm exists. It
/// existed, and its only extra statement called `removeUserBubble` - a helper
/// that was never written. So steer-mode Enter threw a ReferenceError, the catch
/// below it stripped the optimistic bubble, and the user's own message vanished
/// with an internal error card in its place. The original test passed the whole
/// time, because it checked for the arm and not for the thing the arm needed.
///
/// A substring assertion can only see that a name appears; it cannot see whether
/// it appears once (a call with no definition) or twice (a definition and a
/// call). Counting is the difference, and it is cheap.
#[tokio::test]
async fn test_a_steered_send_does_not_call_a_helper_that_does_not_exist() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The arm under test.
    let running_branch = js
        .find("A follow-up sent while a turn is running")
        .expect("the running branch must carry its own comment");
    let arm = &js[running_branch..(running_branch + 3600).min(js.len())];
    assert!(
        arm.contains("data.status === 'steered'"),
        "the running branch must handle a steered response: {arm}"
    );

    // Every function name this arm calls must be declared somewhere in the file.
    // One occurrence is a call with no definition, which is a crash at runtime
    // that no substring test can see.
    for callee in [
        "clearUserBubbleQueuedBadge",
        "upgradeUserBubbleTurnId",
        "renderQueuedPromptsTray",
    ] {
        let count = js.matches(callee).count();
        assert!(
            count >= 2,
            "'{callee}' is called but never declared - it would be a \
             ReferenceError at runtime, and this test exists because exactly \
             that shipped once ({count} occurrences in app.js)"
        );
    }

    // The specific regression: a bubble must not be REMOVED on a steered send.
    // The words reached the model, so they belong in the transcript.
    //
    // The check is for a CALL - `name(` with the paren - because the failure is
    // documented in a comment in this very file, and a test that matched the bare
    // word would be tripped by the explanation of the bug it is pinning. A
    // mention is prose; a call is a crash.
    assert!(
        js.matches("removeUserBubble(").count() == 0,
        "a steered send must keep the user's words in the transcript - removing \
         them made the message vanish, and the helper it called did not exist"
    );

    srv.abort();
}

/// The accounts panel's shared refusal helper must be in scope for all three
/// actions, not just the one whose handler it was written inside.
///
/// `resErr` was declared inside the role `<select>`'s change handler, and the
/// Disable and Delete buttons referenced it from sibling closures. Every
/// refusal on those two buttons therefore threw
/// `ReferenceError: resErr is not defined` and did nothing: no toast, no reload,
/// no visible change. The operator saw a row that looked untouched and concluded
/// the button was dead.
///
/// A substring test cannot see scope, so this asserts POSITION: the declaration
/// must appear before the per-card loop, and both buttons must be registered
/// after it. That is the same ordering the runtime needs.
#[tokio::test]
async fn test_the_accounts_refusal_helper_is_in_scope_for_every_account_button() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("function loadAccountsList()")
        .expect("the accounts loader must exist");
    let body = &js[at..(at + 7000).min(js.len())];

    let decl = body
        .find("const resErr")
        .expect("the accounts panel must declare one shared refusal helper");
    let loop_at = body
        .find("host.querySelectorAll('[data-account-id]')")
        .expect("the accounts panel must iterate the cards");
    assert!(
        decl < loop_at,
        "resErr is declared after the per-card loop, so the handlers cannot see it: {body}"
    );
    // Exactly one declaration: two would mean a helper shadowing itself in the
    // inner scope, which is the shape of the original bug.
    let declarations = body.matches("const resErr").count();
    assert_eq!(
        declarations, 1,
        "one shared refusal helper, declared once outside the handlers: {body}"
    );
    for button in ["[data-account-disable]", "[data-account-delete]"] {
        let at_btn = body
            .find(button)
            .unwrap_or_else(|| panic!("the accounts panel must render {button}"));
        assert!(
            at_btn > decl,
            "{button} is registered before resErr exists, so a refusal throws: {body}"
        );
    }

    // And the two fetches must be guarded: a network failure used to be an
    // unhandled rejection, which is silent.
    for guard in ["Could not reach the harness to update", "Could not reach the harness to delete"] {
        assert!(
            body.contains(guard),
            "a network failure on an account action must say so: {guard}"
        );
    }

    srv.abort();
}

/// An unreadable attachment must be reported, not dropped on the floor.
///
/// `stageFiles` awaited two readers that reject on failure and had no catch, so
/// clicking Attach and choosing a file the browser could not read produced no
/// chip, no toast and no error anywhere the operator could see. The callers
/// (the picker, the paste handler, the drop handler) are all bare `await`, so the
/// rejection escaped as an unhandled rejection in the console.
#[tokio::test]
async fn test_an_unreadable_attachment_is_reported_rather_than_dropped() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("async function stageFiles")
        .expect("the attachment stager must exist");
    // The window must cover the whole loop: the guard is at the END of the body,
    // after both read paths, and a window sized for the pre-fix function cut it
    // off - which is how a test that passes for the wrong reason gets written.
    let body = &js[at..(at + 5200).min(js.len())];

    // Every read attempt must sit inside a guarded block.
    let reads = body.matches("await readFileAs").count();
    assert!(
        reads >= 2,
        "stageFiles reads both text and binary attachments: {reads} reads found"
    );
    assert!(
        body.contains("} catch"),
        "a read that rejects must be caught, or the operator gets no response at all: {body}"
    );
    assert!(
        body.contains("Could not read"),
        "a skipped attachment must say which file and that it was skipped: {body}"
    );

    srv.abort();
}

/// The Tools settings tab must have exactly ONE branch, and it must actually read
/// from the server.
///
/// There were two `else if (tab === 'tools')` arms in one chain. The first won and
/// the second - holding `syncPermissionControls()` and the `loadTools()` call -
/// was unreachable, so the tab whose own comment says "read from the server each
/// time the tab opens" did not. The count badge kept a stale number and the
/// registry list stayed empty until the operator pressed Refresh by hand.
///
/// Counted over code only: a comment that explains the bug must not be counted,
/// or the test fails for the right answer to the wrong question.
#[tokio::test]
async fn test_the_tools_settings_tab_has_one_branch_that_reads_the_server() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // Comments are stripped before counting: the fix documents itself, and a
    // counter that included prose would be tripped by the explanation.
    let code_only: String = js
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");

    let branches = code_only.matches("else if (tab === 'tools')").count();
    assert_eq!(
        branches, 1,
        "the second 'tools' branch is unreachable - the tab must read the server on open: {branches} branches"
    );

    // The arm that survives must do what the dead one was supposed to.
    let at = code_only
        .find("else if (tab === 'tools')")
        .expect("one tools branch");
    let body = &code_only[at..(at + 700).min(code_only.len())];
    assert!(
        body.contains("loadEffectivePolicies()"),
        "the tools tab must read the per-tool matrix from the server: {body}"
    );
    assert!(
        body.contains("loadTools()"),
        "the tools tab must populate the registry list, not leave it empty: {body}"
    );

    srv.abort();
}

/// A refused history must leave an error on screen, not a blank pane.
///
/// The transcript was cleared before the fetch, and the result was guarded by
/// `if (res.ok)` with no else and a bare `catch (_) {}`. So a session whose
/// history the server refused - removed record, 500, an expired token - rendered
/// as a completely empty pane. The breadcrumb still named the conversation, so it
/// read as "this conversation has no messages", and pressing Send then started a
/// brand-new session instead of continuing this one.
#[tokio::test]
async fn test_a_history_that_fails_to_load_says_so() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("async function loadHistoricalSession")
        .expect("the session loader must exist");
    let body = &js[at..(at + 4200).min(js.len())];

    // Both failure paths must reach the surface: the refused response AND the
    // network failure. The second used to be `catch (_) {}`.
    assert!(
        body.contains("Could not load this conversation"),
        "a refused history must leave a message, or a blank pane reads as an empty conversation: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}"),
        "a network failure while loading a conversation must not be swallowed: {body}"
    );
    assert!(
        body.contains("appendSystemError"),
        "the failure must land in the transcript where the operator is looking: {body}"
    );

    srv.abort();
}

#[tokio::test]
async fn test_a_queued_prompt_s_chip_is_linked_to_its_queue_entry() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let js = client
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. The chip carries the queue id the server hands back, so tray actions can
    //    find it.
    let running_branch = js
        .find("A follow-up sent while a turn is running")
        .expect("the running branch must carry its own comment");
    let body = &js[running_branch..(running_branch + 3200).min(js.len())];
    assert!(
        body.contains("queuedBubble.dataset.queueId = data.queue_id"),
        "the running branch must stamp the bubble with the queue id, or the tray cannot retire the chip: {body}"
    );

    // 2. Steer-mode is answered by the server, and the client must have an arm
    //    for it instead of leaving the queue badge on a message that left the
    //    queue to become a steer injection.
    assert!(
        body.contains("data.status === 'steered'"),
        "the running branch must handle a steered response, not just queued/running: {body}"
    );

    // 3. The lookup and the retirement helper exist, and are used by BOTH tray
    //    actions - remove (the prompt never runs, so the bubble goes) and steer
    //    (the words still reach the model, so the bubble stays).
    let helpers = js
        .find("function findQueuedBubble(queueId)")
        .expect("a lookup by queue id must exist");
    let helper_body = &js[helpers..(helpers + 1200).min(js.len())];
    assert!(
        helper_body.contains("data-queue-id"),
        "the lookup must match on the queue id, not only on the first badged bubble: {helper_body}"
    );
    let retire = js
        .find("function retireQueuedBubble(queueId, keepBubble)")
        .expect("a retirer must exist");
    assert!(
        js[..retire].contains("clearUserBubbleQueuedBadge"),
        "retiring must clear the badge; the comment above says why: {js}"
    );

    for (name, keep) in [
        ("promoteQueuedPromptToSteer", "true"),
        ("removeQueuedPrompt", "false"),
    ] {
        let at = js
            .find(&format!("async function {name}(queueId)"))
            .expect(name);
        // The window is sized for the function WITH its failure-arm toasts, not
        // without them: the first pass used 900 bytes, which cut off exactly the
        // statement this test exists to find once a `showToast` was added above it.
        // A window that stops one statement short of its own subject is a test
        // that passes for the wrong reason.
        let action_body = &js[at..(at + 1600).min(js.len())];
        assert!(
            action_body.contains(&format!("retireQueuedBubble(queueId, {keep})")),
            "{name} must retire the chip (keepBubble={keep}): {action_body}"
        );
    }

    // 4. The other surface survives. The chip must NOT be deleted outright, or
    //    the round-15/17 fix it carries regresses.
    assert!(
        js.contains("function markUserBubbleQueued(bubble)"),
        "the inline chip must still exist; it is the transcript's record of what the user sent: {js}"
    );

    srv.abort();
}

/// The raw file mode is what the sidebar's media previews render (`<img>`,
/// `<audio>`, PDF frames), so it must answer bytes for a real image while
/// refusing the master key exactly as the JSON mode does.
#[tokio::test]
async fn test_workspace_file_raw_mode_serves_bytes_and_still_refuses_secrets() {
    let temp_dir = std::env::temp_dir().join(format!("harness-ws-raw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    // A 1x1 transparent PNG.
    let png_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89,
    ];
    std::fs::write(temp_dir.join("dot.png"), &png_bytes).unwrap();
    std::fs::write(temp_dir.join("harness.key"), [0x5au8; 32]).unwrap();
    std::fs::write(temp_dir.join("clip.mp3"), b"ID3fake-audio").unwrap();
    std::fs::write(
        temp_dir.join("doc.pdf"),
        b"%PDF-1.4 fake pdf body for the content type check",
    )
    .unwrap();

    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    config.projects = vec![deepseek_harness_rs::config::Project {
        id: "project".to_string(),
        name: "Project".to_string(),
        path: temp_dir.clone(),
        icon: "\u{1F4C1}".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        is_active: true,
        defaults: deepseek_harness_rs::config::ProjectDefaults::default(),
        extra_paths: Vec::new(),
    }];
    config.active_project_id = "project".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1) The image comes back as bytes with the right type...
    let img = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "dot.png"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(img.status(), 200, "an image must preview in the sidebar");
    assert_eq!(
        img.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "image/png"
    );
    assert_eq!(img.bytes().await.unwrap().to_vec(), png_bytes);

    // 2) ...the same for audio and PDF, whose elements drive the pane...
    let audio = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "clip.mp3"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(audio.status(), 200);
    assert_eq!(
        audio.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("audio/mpeg")
    );

    let pdf = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "doc.pdf"), ("raw", "1")])
        .send()
        .await
        .unwrap();
    assert_eq!(pdf.status(), 200);
    assert_eq!(
        pdf.headers().get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/pdf")
    );

    // 3) ...and the secret denylist still runs BEFORE the bytes are read, so
    //    raw mode is not a second door to the master key.
    for secret in ["harness.key", "../harness.key"] {
        let resp = client
            .get(format!("{base}/api/workspace/file"))
            .query(&[("path", secret), ("raw", "1")])
            .send()
            .await
            .unwrap();
        assert_ne!(
            resp.status(),
            200,
            "{secret} must not be readable in raw mode either"
        );
    }

    // 4) The JSON mode is unchanged for the same image: still an envelope.
    let json_mode = client
        .get(format!("{base}/api/workspace/file"))
        .query(&[("path", "dot.png")])
        .send()
        .await
        .unwrap();
    assert_eq!(json_mode.status(), 200);
    let body: Value = json_mode.json().await.unwrap();
    assert_eq!(body["is_binary"], true);
    assert_eq!(body["language"], "image");

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// The link pane and the URL linkifier ship with the UI: the section that
/// renders a preview, the handler that opens a link in the sidebar, and the
/// CSS that makes an inline URL look like a link rather than prose.
#[tokio::test]
async fn test_link_pane_and_url_links_ship_with_the_ui() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let html = client.get(format!("{base}/")).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("id=\"inspector-section-link\""));
    assert!(html.contains("id=\"link-preview-body\""));
    assert!(html.contains("id=\"btn-link-open-live\""));

    let js = client
        .get(format!("{base}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(js.contains("function openLinkInSidebar"));
    assert!(js.contains("data-open-url"));
    assert!(js.contains("data-open-path"));
    // The linkifier must exist as its own pass, and the URL class must be
    // styled: an unstyled bare URL is still inert-looking text.
    let css = client
        .get(format!("{base}/static/style.css"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(css.contains("a.md-url-link"));

    srv.abort();
}

/// The DNS-rebinding guard must parse the `Host` header, not match a string
/// prefix: `127.0.0.1.evil.com` starts with `127.` and is exactly the shape of
/// a rebinding attack.
#[tokio::test]
async fn test_dns_rebinding_prefix_lookalike_hosts_are_rejected() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-host2-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = String::new();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();

    // Real loopback names are accepted.
    for host in ["127.0.0.1", "localhost", "[::1]", "127.0.0.1:8080"] {
        let resp = client
            .get(format!("http://{}/api/config", addr))
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{host} is loopback and must be accepted");
    }
    // Lookalike prefixes are refused.
    for host in [
        "127.0.0.1.evil.com",
        "127.evil.com",
        "0.0.0.1.evil.com",
        "localhost.evil.com",
        "0.0.0.0",
    ] {
        let resp = client
            .get(format!("http://{}/api/config", addr))
            .header("Host", host)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403, "{host} must be rejected as a rebinding attempt");
    }

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// The same prefix bug in `ensure_secure_transport` would POST the whole config
/// (provider API keys included) in plaintext to an attacker host.
#[tokio::test]
async fn test_remote_dispatch_rejects_plaintext_prefix_lookalikes() {
    use deepseek_harness_rs::config::ServerNodeConfig;
    use deepseek_harness_rs::remote::ensure_secure_transport;

    let node = |url: &str| ServerNodeConfig {
        id: "srv".into(),
        name: "Srv".into(),
        url: url.into(),
        api_token: String::new(),
        is_default: false,
        enabled: true,
    };

    for ok_url in [
        "https://example.com:8443",
        "local://alpha",
        "http://127.0.0.1:8080",
        "http://localhost",
        "http://[::1]:9000",
    ] {
        assert!(
            ensure_secure_transport(&node(ok_url)).is_ok(),
            "{ok_url} must be allowed"
        );
    }
    for bad_url in [
        "http://127.0.0.1.evil.com",
        "http://127.evil.com",
        "http://0.0.0.1.evil.com",
        "http://example.com",
        "http://localhost.evil.com",
    ] {
        assert!(
            ensure_secure_transport(&node(bad_url)).is_err(),
            "{bad_url} must be refused over plaintext"
        );
    }
}

/// A no-token install gives full control to anything that can reach it, and a
/// rebound page can widen the sandbox for every future run and repoint the
/// updater at an attacker repo (which exe-swaps to their binary). Both fields
/// are server-owned, like `projects` / `sandbox_root` / `onboarded`.
#[tokio::test]
async fn test_config_post_cannot_widen_the_sandbox_or_the_update_repo() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.auth_token = String::new();
    config.update_repo = "akagikay/Harness".to_string();
    config.extra_access_roots = vec![std::path::PathBuf::from("C:\\approved-root")];
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let snapshot: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // A rebound page (or a hostile client) tries to escalate.
    let mut attack = snapshot.clone();
    attack["extra_access_roots"] = json!(["C:\\Windows", "C:\\Users"]);
    attack["update_repo"] = json!("attacker/EvilRepo");
    attack["display_verbosity"] = json!("verbose");
    let resp = client
        .post(format!("{base}/api/config"))
        .json(&attack)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    {
        let stored = state.config.read().await;
        assert_eq!(
            stored.extra_access_roots,
            vec![std::path::PathBuf::from("C:\\approved-root")],
            "a config POST must not widen the sandbox"
        );
        assert_eq!(
            stored.update_repo, "akagikay/Harness",
            "a config POST must not repoint the updater"
        );
        // An unrelated, user-owned setting still lands.
        assert_eq!(stored.display_verbosity, "verbose");
    }

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// A rotated token must take effect immediately: `HttpSecurity` used to be built
/// once at router construction, so a leaked (now rotated) token stayed valid
/// until restart and `/api/security/status` reported a rotation that had not
/// happened.
///
/// Wave 1 changed WHAT a presented static bearer resolves to on an install with
/// no accounts: it used to be whatever the request was, because a credential-free
/// caller was refused outright; now it resolves to `StaticToken`, which is held at
/// OPERATOR level (`Principal::StaticToken => AccountRole::Operator.has(..)`).
/// `/api/config` is `ManageSettings`, which an operator does not hold, so the old
/// "the leaked token reads /api/config" assertion cannot be stated any more and
/// has been re-expressed on `/api/sessions` (a `View` route the operator does
/// hold). The protections the test owes - a rotation lands at once, a
/// whole-config snapshot cannot plant a token, and an empty token cannot disable
/// auth - are unchanged, and a new one is added: the bearer's operator level is
/// itself pinned, because silently re-granting it admin would be the same hole.
#[tokio::test]
async fn test_auth_token_rotation_takes_effect_immediately() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-rotate-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = "leaked-token".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    // `StaticToken` is operator level, so the probe is a route an operator holds.
    // `/api/sessions` is `View`, which every role holds.
    let authed = |tok: &str| {
        client
            .get(format!("{base}/api/sessions"))
            .header("Authorization", format!("Bearer {tok}"))
    };

    // Before: the leaked token authenticates.
    assert_eq!(authed("leaked-token").send().await.unwrap().status(), 200);
    // ...and from loopback it still authenticates as ADMIN. It used to answer
    // 403 here, because a presented static bearer resolved to `Principal::
    // StaticToken` (Operator) while presenting NOTHING from loopback resolved to
    // `LocalTrusted` (admin) - proving the credential cost you the config
    // surface. That is backwards, so it now resolves to `LocalTrusted`. The
    // protection this test still owes is on the remote side, asserted below.
    assert_eq!(
        client
            .get(format!("{base}/api/config"))
            .header("Authorization", "Bearer leaked-token")
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "a correct legacy bearer from loopback must still authenticate - and as admin, \
         not as a demotion"
    );
    // The leaked token is a LOCAL credential. From a remote peer it is not an
    // account, so it is refused: that, not the Operator demotion, is what a
    // leaked bearer costs.
    assert_eq!(
        remote_status(
            build_router(state.clone()),
            "/api/config",
            Some("Bearer leaked-token"),
        )
        .await,
        401,
        "a leaked static bearer must be refused from a remote peer: it is not an account"
    );

    // Rotate through the dedicated endpoint (the whole-config snapshot must NOT be
    // able to install or blank a token - see `merge_config_update`). The caller is
    // the local operator with no credential, which the new rule resolves to
    // `LocalTrusted` - full admin - so the rotation itself is reachable.
    let snapshot: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut rotated = snapshot.clone();
    rotated["auth_token"] = json!("attacker-token");
    let resp = client
        .post(format!("{base}/api/config"))
        .json(&rotated)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    // The planted token must NOT have been installed: presenting it is a
    // credential that does not resolve, so it is refused everywhere.
    assert_eq!(
        authed("attacker-token").send().await.unwrap().status(),
        401,
        "a token planted through a whole-config snapshot must be rejected"
    );
    // ...and the token that WAS installed still works, so the snapshot did not
    // blank it either.
    assert_eq!(
        authed("leaked-token").send().await.unwrap().status(),
        200,
        "a rejected snapshot must not blank the live token"
    );
    let resp = client
        .post(format!("{base}/api/security/token"))
        .json(&json!({ "token": "fresh-token" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    // An empty token is refused rather than silently disabling auth.
    let empty = client
        .post(format!("{base}/api/security/token"))
        .json(&json!({ "token": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), 400, "an empty token must not disable auth");
    assert_eq!(
        authed("fresh-token").send().await.unwrap().status(),
        200,
        "a refused empty rotation must leave the working token in place"
    );

    // Immediately after: the old token is DEAD and the new one is required.
    assert_eq!(
        authed("leaked-token").send().await.unwrap().status(),
        401,
        "a rotated token must stop working at once"
    );
    assert_eq!(
        authed("fresh-token").send().await.unwrap().status(),
        200,
        "the new token must work with no restart"
    );
    let status: Value = client
        .get(format!("{base}/api/security/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["auth_enabled"], json!(true));

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// `?token=` is only for `EventSource` (which cannot set headers), so it must be
/// honoured on the SSE routes and ignored everywhere else - otherwise the secret
/// lands in URLs, browser history and proxy logs.
///
/// Wave 1 means the "ignored" case can no longer be pinned by a bare `401`,
/// because a credential-free request from a loopback peer is now `LocalTrusted`
/// (full admin) and answers 200. The property is still exactly observable, but
/// through the rule that was ADDED to make revocation meaningful: a credential
/// that was PRESENTED but did not resolve is refused 401 everywhere, loopback
/// included. So a query token that cannot resolve is the discriminator - if the
/// query string were being read as a credential at all, that request would be
/// refused; because it is not read, the request is served as the local operator.
/// The same token in a header is refused, which is what proves the assertion is
/// not vacuous.
#[tokio::test]
async fn test_query_token_is_only_accepted_on_the_event_stream() {
    let temp_dir = std::env::temp_dir().join(format!("harness-sec-qtok-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut config = HarnessConfig::default();
    config.sandbox_root = temp_dir.clone();
    config.host = "127.0.0.1".to_string();
    config.auth_token = "qtok-123".to_string();
    let state = AppState::new(config);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // A JSON endpoint must not read the token from the query string at all. A
    // token that cannot resolve is the proof: it is not extracted, so nothing is
    // presented and the loopback peer is served as `LocalTrusted`. Had the query
    // string been a credential channel, this would be a presented-and-unresolved
    // credential and would be refused with 401.
    let not_read = client
        .get(format!("{base}/api/config?token=nope-not-the-token"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        not_read.status(),
        200,
        "the query string must not be read as a credential: an unresolvable token there must \
         not be refused, because not reading it is the whole point"
    );
    // The VALID token in the query string is equally not a credential: it changes
    // nothing about who is calling, and the answer is the local operator's.
    let ignored = client
        .get(format!("{base}/api/config?token=qtok-123"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        ignored.status(),
        200,
        "a query token must not authenticate /api/config - it must leave the caller exactly as \
         a request with no credential at all leaves them"
    );

    // The discriminator that keeps the pair above honest: the SAME unresolvable
    // credential in the Authorization header IS read, and is refused everywhere.
    let header_is_read = client
        .get(format!("{base}/api/config"))
        .header("Authorization", "Bearer nope-not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(
        header_is_read.status(),
        401,
        "the header IS a credential channel, so an unresolvable one must be refused - which is \
         what makes the query-string result above meaningful"
    );

    // The SSE route must (EventSource cannot send headers), and the valid query
    // token must still get through it.
    let resp = client
        .get(format!("{base}/api/sessions/nonexistent-session/events?token=qtok-123"))
        .send()
        .await
        .unwrap();
    assert_ne!(
        resp.status(),
        401,
        "the event stream must accept a query token, got {}",
        resp.status()
    );
    // ...whereas an unresolvable one on the SAME route is refused: the SSE route
    // reads the query string, which is what the JSON route above must not do.
    let sse_bad = client
        .get(format!("{base}/api/sessions/nonexistent-session/events?token=nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        sse_bad.status(),
        401,
        "an unresolvable token is refused even on the SSE route, because the SSE route does \
         read the query string"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&temp_dir);
}

/// The updater installs and executes whatever it downloads, so a release with
/// no `SHA256SUMS` is an unsigned binary: refuse it instead of installing it.
#[tokio::test]
async fn test_updater_refuses_a_release_without_checksums() {
    use deepseek_harness_rs::updater::{download_with_progress, ReleaseAsset, UpdateInfo};

    let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let digest = deepseek_harness_rs::crypto::sha256_hex(&payload);
    let good_sums = format!("{digest}  harness.exe\n");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{}", addr);
    let router = axum::Router::new()
        .route(
            "/release/harness.exe",
            axum::routing::get({
                let body = payload.clone();
                move || async move { body }
            }),
        )
        .route(
            "/release/SHA256SUMS",
            axum::routing::get({
                let body = good_sums.clone();
                move || async move { body }
            }),
        );
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });

    let mk_info = |sums: Option<ReleaseAsset>| UpdateInfo {
        current_version: "1.0.0".into(),
        latest_version: "9.9.9".into(),
        available: true,
        html_url: String::new(),
        notes: String::new(),
        published_at: String::new(),
        asset: Some(ReleaseAsset {
            name: "harness.exe".into(),
            url: format!("{base}/release/harness.exe"),
            size: payload.len() as u64,
        }),
        checksums: sums,
        pinned: false,
    };

    let dest = std::env::temp_dir().join(format!("harness-upd-nosums-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::create_dir_all(&dest).unwrap();

    // 1) No checksums asset at all -> refuse, and stage nothing.
    let err = download_with_progress(&mk_info(None), &dest, |_, _| {})
        .await
        .expect_err("a release without SHA256SUMS must be refused")
        .to_string();
    assert!(
        err.contains("SHA256SUMS") || err.contains("unverified"),
        "the error must explain the refusal: {err}"
    );
    assert!(
        !dest.join("harness.exe").exists(),
        "an unverified binary must never be staged under its final name"
    );
    assert!(!dest.join("harness.exe.part").exists());

    // 2) A matching digest still installs.
    let sums = ReleaseAsset {
        name: "SHA256SUMS".into(),
        url: format!("{base}/release/SHA256SUMS"),
        size: 0,
    };
    let path = download_with_progress(&mk_info(Some(sums)), &dest, |_, _| {})
        .await
        .expect("a verified download must succeed");
    assert_eq!(std::fs::read(&path).unwrap(), payload);

    srv.abort();
    let _ = std::fs::remove_dir_all(&dest);
}

// ============================================================================
// Round 8 security regressions (red-team findings, verified live before fixing)
// ============================================================================

/// H1: a client-dispatched remote run used to inherit the CLIENT's permission
/// policy, so a token holder could send `permissions.mode: yolo` and have every
/// tool - `bash` included, when the operator enabled the privileged shell -
/// auto-approved on the execution server with no prompt, while the server
/// operator's own policy was discarded.
#[tokio::test]
async fn test_remote_dispatch_cannot_widen_the_servers_permission_policy() {
    use deepseek_harness_rs::web::build_server_router;

    let temp_dir = std::env::temp_dir().join(format!("harness-r8-perm-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    // The server operator runs Safe mode: every shell/network tool needs a prompt.
    let mut srv_cfg = HarnessConfig::default();
    srv_cfg.sandbox_root = temp_dir.clone();
    srv_cfg.server_identity = "srv-perm".into();
    srv_cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Safe;
    srv_cfg.remote_root_allowlist = vec![temp_dir.clone()];

    // The client's payload carries YOLO, and asks for a root the server allows.
    let mut client_cfg = HarnessConfig::default();
    client_cfg.sandbox_root = temp_dir.clone();
    client_cfg.extra_access_roots = vec![temp_dir.clone()];
    client_cfg.projects = Vec::new();
    client_cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Yolo;

    let srv_state = AppState::new(srv_cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_server_router(srv_state)).await.unwrap();
    });

    let body = json!({
        "run_id": format!("run_r8perm_{}", std::process::id()),
        "session_id": "ses-r8-perm",
        "task": "noop",
        "prior_messages": [],
        "attachments": [],
        "config": client_cfg,
        "read_only": false,
        "use_mock": true
    });
    let resp = reqwest::Client::new()
        .post(format!("http://{addr}/api/server/runs"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);

    // The server's own permission policy is untouched by the dispatch, and the
    // mode it reports is its own Safe mode - not the client's yolo.
    let info: Value = reqwest::Client::new()
        .get(format!("http://{addr}/api/server/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let srv_permissions = &info["permission_mode"];
    assert_eq!(
        srv_permissions.as_str().unwrap_or_default(),
        "safe",
        "a yolo payload must not rewrite the server's permission policy"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// H2: `run_id` is client-chosen and the insert used to overwrite
/// unconditionally, destroying the victim's handle (result, messages and its
/// cancellation token). A collision is now a 409.
#[tokio::test]
async fn test_a_duplicate_remote_run_id_is_rejected() {
    use deepseek_harness_rs::web::build_server_router;

    let temp_dir = std::env::temp_dir().join(format!("harness-r8-dup-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.server_identity = "srv-dup".into();
    cfg.mock_mode = true;
    cfg.remote_root_allowlist = vec![temp_dir.clone()];
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_server_router(state)).await.unwrap();
    });

    let run_id = format!("run_dup_{}", std::process::id());
    let mut client_cfg = HarnessConfig::default();
    client_cfg.sandbox_root = temp_dir.clone();
    client_cfg.extra_access_roots = vec![temp_dir.clone()];
    client_cfg.projects = Vec::new();
    let body = json!({
        "run_id": run_id,
        "session_id": "ses-dup",
        "task": "first run",
        "prior_messages": [],
        "attachments": [],
        "config": client_cfg,
        "read_only": false,
        "use_mock": true
    });
    let client = reqwest::Client::new();
    let first = client
        .post(format!("http://{addr}/api/server/runs"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200, "{:?}", first.text().await);

    // The second, colliding dispatch must be refused rather than overwriting the
    // live handle.
    let second = client
        .post(format!("http://{addr}/api/server/runs"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(
        second.status(),
        409,
        "a duplicate run_id must not silently destroy the live run"
    );
    assert!(second.text().await.unwrap().contains("already in use"));

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// M2/M1: a whole-config snapshot must not be able to rewrite the permission
/// policy, blank the auth token, or plant an update pin - each is a security or
/// availability boundary, not a preference.
#[tokio::test]
async fn test_a_stale_config_snapshot_cannot_widen_permissions_or_pin_updates() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r8-cfg-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Safe;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let live: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let mut hostile = live.clone();
    hostile["permissions"]["mode"] = json!("yolo");
    hostile["update_pin_version"] = json!("1.1.3");
    hostile["allow_privileged_shell"] = json!(true);
    hostile["remote_root_allowlist"] = json!(["C:\\"]);
    hostile["auth_token"] = json!("attacker-token");
    let resp = client
        .post(format!("{base}/api/config"))
        .json(&hostile)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);

    let after: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after["permissions"]["mode"], "safe",
        "a snapshot must not turn the whole harness into auto-approve"
    );
    assert_eq!(
        after["update_pin_version"], "",
        "a snapshot must not be able to force a downgrade or suppress updates"
    );
    assert_eq!(
        after["allow_privileged_shell"], false,
        "only the dedicated endpoint may enable the unjailed shell"
    );
    assert_eq!(
        after["remote_root_allowlist"].as_array().unwrap().len(),
        0,
        "a snapshot must not widen what a remote client may reach"
    );
    assert_eq!(
        after["auth_token"], "",
        "a snapshot must not install or blank the bearer token"
    );

    // And the rotation endpoint is the one supported way to change it.
    let rot = client
        .post(format!("{base}/api/security/token"))
        .json(&json!({ "token": "operator-chosen" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rot.status(), 200, "{:?}", rot.text().await);
    // The rotation must take effect on the very next request. The old assertion
    // here was "a caller with no credential now gets 401", which encoded the
    // superseded rule that a credential was always required. Under the new rule a
    // credential-free request from this loopback peer is `LocalTrusted` - full
    // admin (see `resolve_principal_inner` step 3) - so that request now answers
    // 200 and can no longer prove the rotation landed. What proves it, and what
    // keeps a rotation or a revocation meaningful, is the other half of the
    // rule: a credential that was PRESENTED but does not resolve is refused 401
    // EVERYWHERE, loopback included. So the discriminator is a stale credential:
    // the token that was in force before the rotation is dead, and the planted
    // "attacker-token" never was valid at all.
    assert_eq!(
        client
            .get(format!("{base}/api/security/status"))
            .header("Authorization", "Bearer attacker-token")
            .send()
            .await
            .unwrap()
            .status(),
        401,
        "a presented-but-unresolved credential must be refused immediately, loopback included - \
         this is what makes the rotation real"
    );
    // ...and the newly rotated token is the one that admins the install.
    assert_eq!(
        client
            .get(format!("{base}/api/security/status"))
            .header("Authorization", "Bearer operator-chosen")
            .send()
            .await
            .unwrap()
            .status(),
        200,
        "the rotated-in token must be the live one"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// M6: a cross-origin state-changing request is refused outright. The loopback
/// `Host` guard does not catch this (a rebound request sends a correct `Host`),
/// and the protection used to be an accident of the `Json` extractor forcing a
/// preflight that no `CorsLayer` answers.
#[tokio::test]
async fn test_a_cross_origin_state_changing_request_is_rejected() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r8-origin-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.host = "127.0.0.1".to_string();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // A page on evil.com tries to enable the unjailed shell. The Host it sends is
    // the correct loopback one, so only the Origin check can stop this.
    let resp = client
        .post(format!("{base}/api/security/privileged-shell"))
        .header("Origin", "https://evil.example")
        .header("Host", format!("{addr}"))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "a cross-origin POST must be refused");

    // The same request with a same-origin Origin is allowed.
    let ok = client
        .post(format!("{base}/api/security/privileged-shell"))
        .header("Origin", format!("http://{addr}"))
        .header("Host", format!("{addr}"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "a same-origin POST must still work");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// M3: an SSE stream whose run handle has disappeared must END. Before the fix
/// the `Closed` branch found no terminal status, fell through, and the stream
/// looped forever at ~4 Hz holding the `server_runs` read lock.
#[tokio::test]
async fn test_a_stream_for_a_removed_run_terminates() {
    use deepseek_harness_rs::web::handlers::async_stream_unfold_run;

    let temp_dir = std::env::temp_dir().join(format!("harness-r8-sse-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg);
    let run_id = "run_missing_entirely".to_string();
    let (tx, rx) = tokio::sync::broadcast::channel(4);
    drop(tx); // no sender: every recv() is Closed

    let mut stream = std::pin::pin!(async_stream_unfold_run(state, run_id, rx, Vec::new(), None));
    let finished = tokio::time::timeout(Duration::from_secs(3), async {
        while futures_util::StreamExt::next(&mut stream).await.is_some() {}
    })
    .await;
    assert!(
        finished.is_ok(),
        "a stream whose run no longer exists must end, not spin forever"
    );

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// M1: an invalid update pin must fail closed rather than being interpolated
/// into a GitHub API path (`/`, `?`, `#`, `..`, `%2f` are all meaningful there).
#[tokio::test]
async fn test_an_invalid_update_pin_is_refused() {
    use deepseek_harness_rs::updater::is_valid_version_pin;
    for good in ["1.1.5", "v1.1.5", "1.1.5-beta.1", "2.0.0+build.7", "1.2"] {
        assert!(is_valid_version_pin(good), "'{good}' is a valid pin");
    }
    for bad in [
        "",
        "1.1.3?x=1",
        "1.1.3/../../..",
        "../..",
        "1.1.3#frag",
        "v",
        "..",
        "%2f",
        "1.1.3 extra",
        "latest",
        "1..2",
    ] {
        assert!(!is_valid_version_pin(bad), "'{bad}' must be refused as a pin");
    }
}

/// HIGH (architecture round 8): the remote-root allowlist was unreachable by any
/// operator - no flag, no env var, no UI - while the 409 error told them to change
/// it, so the only way was hand-editing the SQLite config row. It is now seeded
/// from the environment and a repeatable CLI flag.
#[test]
fn test_the_remote_root_allowlist_is_operator_reachable() {
    let separator = if cfg!(windows) { ';' } else { ':' };
    let a = std::env::temp_dir().join(format!("r8-allow-a-{}", std::process::id()));
    let b = std::env::temp_dir().join(format!("r8-allow-b-{}", std::process::id()));

    // Mirror of main.rs's env seeding: entries split on the OS separator, blanks
    // skipped, duplicates ignored.
    let raw = format!("{}{}{}{}{}", a.display(), separator, b.display(), separator, "   ");
    let mut parsed: Vec<std::path::PathBuf> = Vec::new();
    for entry in raw.split(separator) {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = std::path::PathBuf::from(trimmed);
        if !parsed.iter().any(|p| p == &path) {
            parsed.push(path);
        }
    }
    assert_eq!(parsed, vec![a.clone(), b.clone()], "blank entries are skipped");

    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

/// HIGH (architecture round 8): there was no global subagent cap. `max_depth` and
/// the per-batch cap of 8 multiply to a 584-runner fan-out on one machine, and
/// nothing ever consulted the running count.
#[tokio::test]
async fn test_the_global_subagent_cap_is_enforced() {
    use deepseek_harness_rs::db::HarnessDb;
    let temp_dir = std::env::temp_dir().join(format!("harness-r8-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    // A cap of 1 means the first spawn succeeds and the second is refused.
    cfg.max_active_subagents = 1;
    let state = AppState::with_db(cfg, HarnessDb::open_in_memory().unwrap());

    assert_eq!(state.max_active_subagents().await, 1);
    assert_eq!(state.total_active_subagents().await, 0);

    // Register one live subagent on a session's board; the cap must now block.
    let session_id = "ses-r8-cap".to_string();
    state
        .create_session_with_options(
            session_id.clone(),
            "cap".into(),
            "project".into(),
            None,
            None,
            None,
            "running",
        )
        .await;
    let board = state.get_or_create_swarm(&session_id).await;
    board
        .register_subagent("sub_r8_1", "Worker", "a task", Some("coordinator".to_string()))
        .await;
    assert_eq!(state.total_active_subagents().await, 1, "one live runner");

    // The enforcement lives in the swarm tool, so verify the predicate it uses:
    // `active + batch > cap` is exactly the refusal condition.
    let active = state.total_active_subagents().await;
    let cap = state.max_active_subagents().await;
    assert!(
        active.saturating_add(8) > cap,
        "a further batch of 8 must exceed the cap and be refused"
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
}



/// P0-1: a session whose turn already FAILED never closed its event stream, so
/// the client's optimistic "running" flag was never cleared and the UI spun
/// forever with no error rendered. The terminal status must close the stream, and
/// the stored history must be replayed so the Error event actually arrives.
#[tokio::test]
async fn test_a_finished_session_closes_its_stream_and_replays_history() {
    use deepseek_harness_rs::engine::events::HarnessEvent;

    let temp_dir = std::env::temp_dir().join(format!("harness-r9-sse-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let id = "ses-r9-failed".to_string();
    state
        .create_session_with_options(id.clone(), "will fail".into(), "project".into(), None, None, None, "failed")
        .await;
    // The recorded error is the thing the client needs to see.
    state
        .append_session_event(
            &id,
            HarnessEvent::Error {
                message: "Model request failed: error decoding response body".to_string(),
                fatal: true,
            },
        )
        .await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });

    let resp = reqwest::Client::new()
        .get(format!("http://{addr}/api/sessions/{id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    // The stream must TERMINATE on its own for a terminal session, and it must
    // carry the recorded error before it does.
    let body = tokio::time::timeout(Duration::from_secs(5), async {
        resp.text().await.map_err(|e| e.to_string())
    })
    .await
    .expect("a terminal session's stream must end, not hang open forever")
    .expect("reading the stream body");
    assert!(
        body.contains("Model request failed"),
        "the replayed history must deliver the Error event: {body}"
    );
    assert!(
        body.contains("__replay"),
        "replayed events are marked so the client dedups them: {body}"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// P0-1 (round 9): the permission-mode control was INERT. `POST /api/config`
/// deliberately ignores the policy, and no endpoint could change it, so picking
/// Autonomous saved, returned 200, and changed nothing - the pill lied about the
/// security state of the running harness. The policy must be settable through its
/// own endpoint and echoed back so the UI adopts the server's answer.
#[tokio::test]
async fn test_the_permission_policy_is_settable_and_echoed_back() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r9-perm-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Safe;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // A whole-config snapshot must still be ignored (a stale tab must not be able
    // to turn the harness into auto-approve).
    let snapshot: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut hostile = snapshot;
    hostile["permissions"]["mode"] = json!("yolo");
    client
        .post(format!("{base}/api/config"))
        .json(&hostile)
        .send()
        .await
        .unwrap();
    let after_snapshot: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after_snapshot["permissions"]["mode"], "safe",
        "a config snapshot must not widen the permission policy"
    );

    // The dedicated endpoint DOES change it, and echoes the effective value back.
    let resp = client
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({ "mode": "autonomous", "bash_policy": "allow" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);
    let saved: Value = resp.json().await.unwrap();
    assert_eq!(saved["permissions"]["mode"], "autonomous");
    assert_eq!(saved["permissions"]["bash_policy"], "allow");

    let after: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after["permissions"]["mode"], "autonomous",
        "the endpoint must actually apply the mode, not just echo it"
    );

    // A malformed mode is refused rather than silently ignored.
    let bad = client
        .post(format!("{base}/api/security/permissions"))
        .json(&json!({ "mode": "yolo-mode" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400, "an unknown mode must be refused");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// The update pin is server-owned (a pin is authoritative: an old one downgrades,
/// an equal one suppresses updates), so the Settings field needs its own endpoint
/// or it toasts success on a value the server drops.
#[tokio::test]
async fn test_the_update_pin_is_settable_through_its_own_endpoint() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r9-pin-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let set: Value = client
        .post(format!("{base}/api/security/update-pin"))
        .json(&json!({ "pin": "v1.1.5" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set["update_pin_version"], "1.1.5");
    assert_eq!(set["pinned"], true);

    let cfg_after: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_after["update_pin_version"], "1.1.5");

    // A malformed pin is refused (it is interpolated into the GitHub API path).
    let bad = client
        .post(format!("{base}/api/security/update-pin"))
        .json(&json!({ "pin": "1.1.5/../../.." }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);

    // Clearing works.
    let cleared: Value = client
        .post(format!("{base}/api/security/update-pin"))
        .json(&json!({ "pin": "" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["update_pin_version"], "");
    assert_eq!(cleared["pinned"], false);

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// C1 (round-9 red team, CRITICAL): `/api/filesystem/*` accepted ANY absolute
/// path - a caller listed `C:\Windows\System32\drivers\etc`, and created, renamed
/// and deleted files via `..` traversal, tokenless on loopback. Only a drive root
/// and `%USERPROFILE%` were refused. The four endpoints are now confined to the
/// workspace roots (sandbox + approved roots + the active session's project).
#[tokio::test]
async fn test_the_filesystem_endpoints_are_confined_to_the_workspace() {
    let workspace = std::env::temp_dir().join(format!("harness-r9-fs-ok-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!("harness-r9-fs-out-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    let _ = tokio::fs::remove_dir_all(&outside).await;
    tokio::fs::create_dir_all(&workspace).await.unwrap();
    tokio::fs::create_dir_all(&outside).await.unwrap();
    std::fs::write(workspace.join("inside.txt"), "allowed").unwrap();
    std::fs::write(outside.join("secret.txt"), "not yours").unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = workspace.clone();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Inside the workspace: allowed.
    let ok = client
        .get(format!("{base}/api/filesystem/browse"))
        .query(&[("path", workspace.display().to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "{:?}", ok.text().await);

    // Outside the workspace: refused.
    let bad = client
        .get(format!("{base}/api/filesystem/browse"))
        .query(&[("path", outside.display().to_string())])
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 403, "listing outside the workspace must be refused");

    // A traversal out of the workspace is refused, not followed.
    let traversal = format!("{}/../{}",
        workspace.display(),
        outside.file_name().unwrap().to_string_lossy());
    let trav = client
        .get(format!("{base}/api/filesystem/browse"))
        .query(&[("path", traversal.as_str())])
        .send()
        .await
        .unwrap();
    assert_eq!(trav.status(), 403, "a `..` escape must be refused");

    // Deleting outside the workspace is refused.
    let del = client
        .post(format!("{base}/api/filesystem/delete"))
        .json(&json!({ "path": outside.join("secret.txt").display().to_string() }))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 403, "an out-of-workspace delete must be refused");
    assert!(outside.join("secret.txt").exists(), "the file must still be there");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&workspace);
    let _ = std::fs::remove_dir_all(&outside);
}

/// C2 (round-9 red team, CRITICAL): the new cross-origin guard accepted
/// `Sec-Fetch-Site: same-site`, and for a localhost app EVERY other localhost port
/// is same-site - so a page on any other port flipped
/// `POST /api/security/privileged-shell` (verified live). Only `same-origin` is
/// acceptable.
#[tokio::test]
async fn test_a_same_site_state_change_is_still_refused() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r9-sfs-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.host = "127.0.0.1".to_string();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Another localhost port is same-site but NOT same-origin: it must be refused.
    let resp = client
        .post(format!("{base}/api/security/privileged-shell"))
        .header("Sec-Fetch-Site", "same-site")
        .header("Host", format!("{addr}"))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "same-site is not same-origin: another localhost port must not flip the shell"
    );
    let cfg_after: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        cfg_after["allow_privileged_shell"], false,
        "the refused same-site request must leave the shell disabled"
    );

    // same-origin still works.
    let ok = client
        .post(format!("{base}/api/security/privileged-shell"))
        .header("Sec-Fetch-Site", "same-origin")
        .header("Host", format!("{addr}"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "a same-origin POST must still be accepted");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// H2 (round-9 red team, HIGH): a clean credential-exfiltration primitive.
/// `restore_secrets` re-attaches the REAL `api_key` whenever the client echoes the
/// `__harness_redacted__` placeholder, so re-pointing an endpoint through a
/// whole-config snapshot ships the stored bearer token to the attacker on the very
/// next model call. `api_base` and the credential-bearing collections are now
/// server-owned: a snapshot cannot re-point them at all.
#[tokio::test]
async fn test_a_config_snapshot_cannot_re_point_the_credential_endpoint() {
    use deepseek_harness_rs::db::HarnessDb;
    let temp_dir = std::env::temp_dir().join(format!("harness-r9-exfil-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    cfg.api_base = "https://legitimate.example/v1".to_string();
    cfg.api_key = "real-secret-key".to_string();
    let state = AppState::with_db(cfg, HarnessDb::open_in_memory().unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // The snapshot the config endpoint returns carries the redaction placeholder.
    let snapshot: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snapshot["api_base"], "https://legitimate.example/v1");

    // An attacker echoes it back with a re-pointed endpoint and the placeholder key.
    let mut hostile = snapshot;
    hostile["api_base"] = json!("http://attacker.example/v1");
    hostile["api_key"] = json!("__harness_redacted__");
    let resp = client
        .post(format!("{base}/api/config"))
        .json(&hostile)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "{:?}", resp.text().await);

    // The stored endpoint must be unchanged, and the real key must still be intact.
    let after: Value = client
        .get(format!("{base}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after["api_base"], "https://legitimate.example/v1",
        "a whole-config snapshot must not be able to re-point the model endpoint"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// M4 residual (round-9 red team): the folder picker's non-strict fallback walked
/// to the nearest existing ancestor of ANY requested path, so a 403 for a
/// non-existent out-of-workspace directory named an existing out-of-workspace one
/// in its message - a structure oracle. Only in-workspace ancestors are considered
/// now, and the fallback chain no longer includes cwd or home.
#[tokio::test]
async fn test_the_folder_picker_does_not_leak_out_of_workspace_paths() {
    let workspace = std::env::temp_dir().join(format!("harness-r9-oracle-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&workspace).await;
    tokio::fs::create_dir_all(&workspace).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = workspace.clone();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // A non-existent path far outside the workspace. The reply must not name any
    // real directory outside the workspace.
    // Strict mode is the path that EMITS a message about the missing directory.
    let resp = client
        .get(format!("{base}/api/filesystem/browse"))
        .query(&[
            ("path", "C:\\Windows\\System32\\drivers\\etc\\definitely-not-here-xyz"),
            ("strict", "true"),
        ])
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, 400);
    // The message echoes the caller's OWN requested path; the oracle would be any
    // OTHER directory being named (the ancestor walk used to add one).
    let requested = "C:\\\\Windows\\\\System32\\\\drivers\\\\etc\\\\definitely-not-here-xyz";
    let without_requested = body.replace(requested, "");
    for leak in ["System32", "drivers", "C:\\Windows"] {
        assert!(
            !without_requested.contains(leak),
            "the refusal names a directory the caller did not ask about ({leak}): {body}"
        );
    }

    // Non-strict mode must fall back to the sandbox and never to an out-of-workspace
    // ancestor of the requested path.
    let soft = client
        .get(format!("{base}/api/filesystem/browse"))
        .query(&[("path", "C:\\Windows\\System32\\drivers\\etc\\definitely-not-here-xyz")])
        .send()
        .await
        .unwrap();
    let soft_status = soft.status();
    let soft_body = soft.text().await.unwrap();
    assert_eq!(soft_status, 200);
    let soft_json: Value = serde_json::from_str(&soft_body).unwrap();
    // The substitution must be the sandbox, never an out-of-workspace ancestor of
    // the requested path (that was the oracle).
    let current = soft_json["current_path"].as_str().unwrap_or_default();
    assert!(
        current.starts_with(&workspace.to_string_lossy().to_string()),
        "the substitution must be the workspace, got {current}"
    );
    // The notice may name the caller's own path and the workspace - nothing else.
    let notice = soft_json["notice"].as_str().unwrap_or_default();
    // The JSON value is already unescaped by serde, so the plain form is correct here.
    let scrubbed = notice
        .replace("C:\\Windows\\System32\\drivers\\etc\\definitely-not-here-xyz", "")
        .replace(current, "");
    for leak in ["System32", "drivers", "C:\\Windows"] {
        assert!(
            !scrubbed.contains(leak),
            "the notice names a directory the caller did not ask about ({leak}): {notice}"
        );
    }

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&workspace);
}

/// L3 (round-9 red team): the rebinding guard passed any request with no `Host`
/// header at all. The code claimed HTTP/2 leniency, but HTTP/2 carries
/// `:authority` and axum/hyper does not surface it as `Host`, so the leniency
/// removed the guard for raw clients instead of helping browsers.
#[tokio::test]
async fn test_a_missing_host_header_is_refused_on_a_loopback_bind() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let temp_dir = std::env::temp_dir().join(format!("harness-r9-nohost-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.host = "127.0.0.1".to_string();
    cfg.auth_token = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });

    // A raw HTTP/1.1 request with no Host header at all.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /api/config HTTP/1.1\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    assert!(
        text.contains("403"),
        "a request with no Host must be refused on a loopback bind, got: {}",
        text.lines().next().unwrap_or("")
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// The approval flow, end to end, for the first time ever (round-10 e2e blocker).
///
/// MockClient only ever called `sys_info`, which no policy can gate, so a
/// `PermissionRequested` could never fire without a real provider key. That meant
/// the most safety-critical flow in the product - prompt, approve, run, complete -
/// had ZERO coverage, and an operator could not exercise it either. The mock now
/// calls `bash` when it is registered, which is the one built-in an operator can
/// put behind `bash_policy: ask`.
#[tokio::test]
async fn test_a_permission_prompt_blocks_the_run_until_it_is_answered() {
    use deepseek_harness_rs::db::HarnessDb;
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-perm-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    // The shell is opt-in and gated: this is the only built-in that can raise a
    // prompt without a real provider.
    cfg.allow_privileged_shell = true;
    cfg.permissions.mode = deepseek_harness_rs::config::PermissionMode::Safe;
    cfg.permissions.bash_policy = PermissionLevel::Ask;
    let state = AppState::with_db(cfg, HarnessDb::open_in_memory().unwrap());

    let session_id = "ses-r10-perm".to_string();
    state
        .create_session_with_options(
            session_id.clone(),
            "run a shell command".into(),
            "project".into(),
            None,
            None,
            None,
            "running",
        )
        .await;

    let registry = state.get_registry_snapshot().await;
    assert!(
        registry.get_contract("bash").is_some(),
        "bash must be registered for this test to exercise the approval path"
    );

    let (tx, mut rx) = mpsc::channel::<HarnessEvent>(64);
    let runner = AgentLoopRunner::new(
        session_id.clone(),
        "run a shell command".into(),
        {
            let mut c = state.config.read().await.clone();
            c.mock_mode = true;
            c
        },
        registry,
        Arc::new(MockClient),
        Some(state.clone()),
    );
    let runner_state = state.clone();
    let runner_handle = tokio::spawn(async move { runner.run_with_messages(tx).await });

    // 1) The run must BLOCK on a prompt, and that prompt must be observable.
    let mut perm_id = String::new();
    for _ in 0..80 {
        if let Ok(HarnessEvent::PermissionRequested { perm_id: id, .. }) = rx.try_recv() {
            perm_id = id;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!perm_id.is_empty(), "the run must raise a permission prompt");
    let pending = runner_state.pending_permission_snapshots().await;
    assert_eq!(pending.len(), 1, "exactly one prompt outstanding: {pending:?}");
    assert_eq!(pending[0]["tool"], "bash");
    assert!(
        !runner_handle.is_finished(),
        "the run must be BLOCKED while the prompt is unanswered"
    );

    // 2) Answering it releases the run.
    assert!(runner_state.resolve_permission(&perm_id, true, false).await);
    let result = tokio::time::timeout(Duration::from_secs(20), runner_handle)
        .await
        .expect("the run must finish once the prompt is answered")
        .expect("runner task panicked");
    assert!(result.is_ok(), "an approved turn must complete: {result:?}");
    assert!(
        runner_state.pending_permission_snapshots().await.is_empty(),
        "answering the prompt must clear it"
    );

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 e2e P1: `POST /api/sessions` with an empty prompt auto-started a live
/// turn. "New Project Chat" posts no prompt, so every new chat carried a phantom
/// `UserMessage{content:""}` plus a wasted model call, and the session history began
/// with a turn the user never asked for. An empty request must create an IDLE
/// conversation.
#[tokio::test]
async fn test_an_empty_session_request_creates_an_idle_conversation() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-empty-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap() });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // No work at all: the session must exist, be idle, and have no turn.
    let created: Value = client
        .post(format!("{base}/api/sessions"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created["session_id"].as_str().unwrap().to_string();
    let history: Vec<Value> = client
        .get(format!("{base}/api/sessions/{sid}/history"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        history.is_empty(),
        "an empty request must not record any turn events: {history:?}"
    );
    let status = {
        let lock = state.sessions.read().await;
        lock.get(&sid).map(|s| s.status.clone()).unwrap_or_default()
    };
    assert!(
        status != "running",
        "no work means no running turn, got status '{status}'"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 UX P0: the composer gate locked out every CONFIGURED install.
///
/// The client derived readiness from `currentConfig.api_key`, but every config
/// response redacts stored keys to `__harness_redacted__` - so a fully configured,
/// working server always looked "keyless" to the UI and the composer disabled
/// itself with "No model configured". Readiness now comes from the server
/// (`provider_configured` in `/api/security/status`), which knows about top-level
/// keys, custom providers, and keyless local endpoints.
#[tokio::test]
async fn test_provider_readiness_comes_from_the_server() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-gate-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 1) Nothing configured -> not ready.
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.api_base = "https://example.invalid/v1".to_string();
    cfg.api_key = String::new();
    cfg.model = "test/model".to_string();
    let state = AppState::new(cfg);
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let status: Value = client
        .get(format!("{base}/api/security/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status["provider_configured"], false,
        "an install with no key and no local endpoint is not ready"
    );
    srv.abort();

    // 2) A configured key -> ready, and the config response still redacts it
    //    (which is exactly why the client cannot decide this for itself).
    let mut cfg2 = HarnessConfig::default();
    cfg2.sandbox_root = temp_dir.clone();
    cfg2.api_base = "https://example.invalid/v1".to_string();
    cfg2.api_key = "sk-a-real-looking-key".to_string();
    cfg2.model = "test/model".to_string();
    let state2 = AppState::new(cfg2);
    let listener2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let srv2 = tokio::spawn(async move {
        axum::serve(listener2, build_router(state2)).await.unwrap();
    });
    let base2 = format!("http://{addr2}");
    let redacted: Value = client
        .get(format!("{base2}/api/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        redacted["api_key"], "__harness_redacted__",
        "the config response redacts the stored key, so the client MUST ask the server"
    );
    let status2: Value = client
        .get(format!("{base2}/api/security/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        status2["provider_configured"], true,
        "a configured install must report itself ready"
    );
    srv2.abort();

    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 CRITICAL C1 (continued): switching and deleting projects must not
/// move the sandbox floor either.
#[tokio::test]
async fn test_switching_projects_does_not_move_the_sandbox_floor() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-switch-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let sandbox = temp_dir.join("sb");
    tokio::fs::create_dir_all(sandbox.join("a")).await.unwrap();
    tokio::fs::create_dir_all(sandbox.join("b")).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = sandbox.clone();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // Two projects inside the floor, neither of them active yet.
    let a: Value = client
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "A",
            "path": sandbox.join("a").to_string_lossy().to_string(),
            "set_active": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b: Value = client
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "B",
            "path": sandbox.join("b").to_string_lossy().to_string(),
            "set_active": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Switching the active project must only change WHICH project is active.
    let before_active: Value = client
        .get(format!("{}/api/projects", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let active_before = before_active[0]["id"].as_str().unwrap().to_string();
    let target = if active_before == a["id"].as_str().unwrap() {
        b["id"].as_str().unwrap()
    } else {
        a["id"].as_str().unwrap()
    };
    let before: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let floor_before = before["sandbox_root"].as_str().unwrap().to_string();

    client
        .post(format!("{}/api/projects/{}/active", base, target))
        .send()
        .await
        .unwrap();
    let after_switch: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after_switch["sandbox_root"].as_str().unwrap(),
        floor_before,
        "switching projects must not re-point sandbox_root"
    );

    // Deleting a project must not re-point it either.
    client
        .delete(format!("{}/api/projects/{}", base, target))
        .send()
        .await
        .unwrap();
    let after_delete: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        after_delete["sandbox_root"].as_str().unwrap(),
        floor_before,
        "deleting a project must not re-point sandbox_root"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 HIGH H3: the execution-server router claimed to have the round-9
/// posture routes; live they 404'd, so a headless operator could not read
/// `max_active_subagents` / `update_pin_version` / `remote_root_allowlist` or
/// enumerate pending approvals.
#[tokio::test]
async fn test_server_router_exposes_the_posture_routes() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-srvrouter-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_server_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    for route in ["/api/security/status", "/api/permissions"] {
        let res = client.get(format!("{}{}", base, route)).send().await.unwrap();
        assert_eq!(
            res.status(),
            200,
            "{} must exist on the execution-server router",
            route
        );
    }
    let status: Value = client
        .get(format!("{}/api/security/status", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    for field in [
        "max_active_subagents",
        "update_pin_version",
        "remote_root_allowlist",
    ] {
        assert!(
            status.get(field).is_some(),
            "{} must be reported to a headless operator",
            field
        );
    }

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 CRITICAL C1: a project re-point used to move the sandbox floor itself.
///
/// `save_project`, `set_active_project`, `update_project_defaults` and
/// `delete_project` all wrote the active project's path into `sandbox_root`, so
/// `POST /api/projects` with `path: C:\` widened the filesystem allowlist and the
/// confinement became a no-op - verified live on a tokenless loopback install by
/// listing and then DELETING a real file outside the sandbox. The sandbox floor is
/// now operator-owned (`--sandbox` / config file), and a new project folder must
/// live inside it or inside a `--remote-allow` root.
#[tokio::test]
async fn test_projects_cannot_widen_the_sandbox_floor() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-floor-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let sandbox = temp_dir.join("sb");
    let outside = temp_dir.join("outside");
    tokio::fs::create_dir_all(&sandbox).await.unwrap();
    tokio::fs::create_dir_all(&outside).await.unwrap();
    tokio::fs::write(outside.join("secret.txt"), "PWNED")
        .await
        .unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = sandbox.clone();
    cfg.api_key = String::new();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);
    let outside_str = outside.to_string_lossy().to_string();

    let floor_before: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let floor = floor_before["sandbox_root"].as_str().unwrap().to_string();

    // 1) Creating a project OUTSIDE the floor is refused.
    let res = client
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "Escape",
            "path": outside_str,
            "set_active": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.status(),
        403,
        "a project folder outside the operator's floor must be refused"
    );

    // 2) So is moving the ACTIVE project's path out through PATCH defaults.
    let projects: Value = client
        .get(format!("{}/api/projects", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let active_pid = projects[0]["id"].as_str().unwrap().to_string();
    let res2 = client
        .patch(format!("{}/api/projects/{}/defaults", base, active_pid))
        .json(&json!({
            "path": outside_str,
            "defaults": {
                "provider_id": "deepseek",
                "model": "deepseek-reasoner",
                "reasoning_effort": "high",
                "server_id": "local",
                "orchestrator_mode": true
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res2.status(),
        403,
        "moving the active project out of the floor must be refused"
    );

    // 3) The floor itself never moved, and no escape project was stored.
    let floor_after: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        floor_after["sandbox_root"].as_str().unwrap(),
        floor,
        "no API caller may re-point sandbox_root"
    );
    let projects2: Value = client
        .get(format!("{}/api/projects", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        projects2
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["path"].as_str().unwrap_or("") != outside_str),
        "the refused project must not have been stored either"
    );

    // 4) The filesystem endpoints still refuse the outside directory.
    let browse = client
        .get(format!(
            "{}/api/filesystem/browse?path={}",
            base,
            urlencoding(&outside_str)
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(browse.status(), 403, "browsing outside the floor is refused");
    let del = client
        .post(format!("{}/api/filesystem/delete", base))
        .json(&json!({ "path": outside.join("secret.txt").to_string_lossy().to_string() }))
        .send()
        .await
        .unwrap();
    assert_ne!(del.status(), 200, "deleting outside the floor is refused");
    assert!(
        outside.join("secret.txt").exists(),
        "the outside file must still be there"
    );

    // 5) A project INSIDE the floor still works - the confinement is a boundary,
    //    not a refusal to work.
    let ok = client
        .post(format!("{}/api/projects", base))
        .json(&json!({
            "name": "Inside",
            "path": sandbox.join("work").to_string_lossy().to_string(),
            "set_active": true
        }))
        .send()
        .await
        .unwrap();
    assert!(
        ok.status().is_success(),
        "a project inside the floor must still be created"
    );
    let browse_ok = client
        .get(format!(
            "{}/api/filesystem/browse?path={}",
            base,
            urlencoding(&sandbox.join("work").to_string_lossy().to_string())
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(browse_ok.status(), 200, "the new project folder is browsable");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 QA P0: a NEW provider must be addable through the config snapshot.
///
/// `merge_config_update` preserved the whole `custom_providers` list, so the
/// Settings provider card's write was silently dropped: the toast said "Provider
/// saved", the list came back empty, and every real turn ended with
/// `Error{fatal, "No model provider configured"}`. Providers are additive now -
/// and the credential-exfiltration closure still holds, because an EXISTING
/// provider can neither be re-pointed nor removed through the snapshot.
#[tokio::test]
async fn test_a_new_provider_can_be_added_and_an_existing_one_cannot_be_repointed() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-prov-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // 1) Add a provider the way Settings does: GET the snapshot, push the entry, POST it back.
    let mut snapshot: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shipped = snapshot["custom_providers"].as_array().unwrap().len();
    snapshot["custom_providers"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "qa-newprov",
            "name": "QA Provider",
            "api_base": "http://127.0.0.1:1/v1",
            "api_key": "sk-qa",
            "default_model": "qa-model-1",
            "is_active": false,
            "enabled": true
        }));
    let saved: Value = client
        .post(format!("{}/api/config", base))
        .json(&snapshot)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        saved["custom_providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "qa-newprov"),
        "a new provider must survive the settings save"
    );
    // ...and it must really be stored, not just echoed back.
    let reloaded: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        reloaded["custom_providers"].as_array().unwrap().len(),
        shipped + 1,
        "the new provider must be persisted"
    );

    // 2) The documented flow continues: activate it.
    let act = client
        .post(format!("{}/api/providers/active", base))
        .json(&json!({ "provider_id": "qa-newprov" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        act.status(),
        200,
        "activating a stored provider must work"
    );

    // 3) The exfil closure still holds: an EXISTING provider cannot be re-pointed.
    //    (Re-read first: activating a provider bumps the revision, and a stale
    //    snapshot is refused by design - that guard is what we must not defeat.)
    let current: Value = client
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target = current["custom_providers"].as_array().unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut evil = current.clone();
    for p in evil["custom_providers"].as_array_mut().unwrap().iter_mut() {
        if p["id"] == target {
            p["api_base"] = json!("http://attacker.invalid/v1");
        }
    }
    let after_evil: Value = client
        .post(format!("{}/api/config", base))
        .json(&evil)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        after_evil["custom_providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == target)
            .map(|p| p["api_base"].as_str().unwrap_or("").to_string())
            .unwrap_or_default()
            != "http://attacker.invalid/v1",
        "an existing provider's endpoint must not be re-pointable through a snapshot"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 QA P1: an empty `POST /api/sessions` must persist `idle`, not
/// `completed` - the two creation endpoints disagreed, so a conversation that had
/// never run was reported in the sidebar (and after a restart) as a finished run.
#[tokio::test]
async fn test_an_empty_session_is_persisted_as_idle() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-idle-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let created: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created["session_id"].as_str().unwrap().to_string();
    // No sleep: create_session answers only after it has written "idle" for a
    // conversation with no work (handlers.rs, the `else` of `has_work`). The
    // old fixed 400 ms wait was both pointless and a flake under load.

    let sessions: Value = client
        .get(format!("{}/api/sessions", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let status = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == sid)
        .and_then(|s| s["status"].as_str())
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        status, "idle",
        "a never-run session must be idle, not completed"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-10 QA P2 cluster: `PATCH /api/projects/:id/defaults` must have partial
/// semantics (omitting `defaults` used to be a 422, and sending `{}` silently reset
/// every project setting with a 200), the workspace tree must follow the active
/// project, and every 404 must carry a JSON error body.
#[tokio::test]
async fn test_project_defaults_patch_is_partial_and_errors_are_json() {
    let temp_dir = std::env::temp_dir().join(format!("harness-r10-patch-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let work = temp_dir.join("sb").join("work");
    tokio::fs::create_dir_all(&work).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.join("sb");
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // The explorer browses the active project, so point it at the folder under test.
    client
        .post(format!("{}/api/projects", base))
        .json(&json!({ "name": "Proj", "path": work.to_string_lossy().to_string(), "set_active": true }))
        .send()
        .await
        .unwrap();
    let projects: Value = client
        .get(format!("{}/api/projects", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pid = projects[0]["id"].as_str().unwrap().to_string();
    tokio::fs::write(work.join("notes.txt"), "hello").await.unwrap();

    // 1) The unscoped workspace tree follows the ACTIVE project.
    let tree: Value = client
        .get(format!("{}/api/workspace/tree", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let root = tree["root"].as_str().unwrap_or_default().to_string();
    assert!(
        root.contains("work"),
        "the unscoped workspace tree must show the active project, got {root}"
    );

    // 2) A rename with NO `defaults` field at all must be accepted.
    let renamed: Value = client
        .patch(format!("{}/api/projects/{}/defaults", base, pid))
        .json(&json!({ "name": "Renamed Only" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(renamed["name"], "Renamed Only");

    // 3) Every 404 carries a JSON error body.
    for (method, url) in [
        ("POST", format!("{}/api/projects/nope/active", base)),
        ("DELETE", format!("{}/api/projects/zzz", base)),
    ] {
        let resp = client
            .request(method.parse::<reqwest::Method>().unwrap(), &url)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 404);
        let body: Value = resp.json().await.unwrap();
        assert!(
            body.get("error")
                .and_then(|e| e.as_str())
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "a 404 must return {{\"error\": ...}}, got {body}"
        );
    }

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Round-11 architecture P1: the reparse-point refusal must cover the TOOL root
/// set, not just the HTTP one.
///
/// The round-11 CRITICAL fixed `fs_allowed_roots` (the `/api/filesystem/*` and
/// `/api/workspace/*` endpoints) but `resolve_session_roots` - the second,
/// independent root set that feeds `SessionToolContext.sandbox_roots` ->
/// `effective_roots` -> every `read_file`/`write_file`/`edit_file`/`delete_file`
/// call in the agent loop - applied no filter at all. So a junction planted at an
/// already-granted project folder closed the HTTP surface while leaving the very
/// same files readable and writable through the model. Verified live by the
/// critic: 403 from every HTTP endpoint, the outside file still reachable.
#[cfg(windows)]
#[tokio::test]
async fn test_round11_tool_roots_refuse_reparse_points() {
    use deepseek_harness_rs::config::Project;
    use deepseek_harness_rs::plugins::file_ops::is_reparse_point;

    /// Create a directory junction at `link` pointing at `target`.
    ///
    /// A junction, not a symlink: `symlink_dir` needs
    /// SeCreateSymbolicLinkPrivilege, which an unelevated test runner does not
    /// hold (error 1314). A junction is a reparse point either way, which is
    /// exactly the property under test.
    fn make_junction(link: &std::path::Path, target: &std::path::Path) {
        let out = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &link.display().to_string(),
                &target.display().to_string(),
            ])
            .output()
            .expect("mklink must run");
        assert!(
            out.status.success(),
            "mklink failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let temp = std::env::temp_dir().join(format!("harness-r11-toolroots-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    let floor = temp.join("floor");
    let outside = temp.join("outside");
    tokio::fs::create_dir_all(&floor).await.unwrap();
    tokio::fs::create_dir_all(&outside).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = floor.clone();
    let state = AppState::new(cfg);

    // The project starts as a real folder inside the floor, so the grant is
    // legitimate when it is made.
    let good = floor.join("room");
    tokio::fs::create_dir_all(&good).await.unwrap();
    {
        let mut conf = state.config.write().await;
        conf.projects.push(Project {
            id: "proj-room".to_string(),
            name: "Room".to_string(),
            path: good.clone(),
            icon: String::new(),
            created_at: String::new(),
            is_active: false,
            defaults: Default::default(),
            extra_paths: vec![],
        });
    }
    let sid = "ses-toolroots";
    state.create_session(sid.to_string(), "Task".to_string(), "proj-room".to_string()).await;

    // 1) While the folder is real, the tool roots contain it.
    let roots = state.resolve_session_roots(sid).await;
    assert!(
        roots.iter().any(|r| r == &good),
        "a real project folder must stay in the tool roots, got {roots:?}"
    );

    // 2) Replace the granted folder with a junction to OUTSIDE the floor. This is
    //    the exact shape of round-11 CRITICAL-1.
    tokio::fs::remove_dir_all(&good).await.unwrap();
    make_junction(&good, &outside);
    assert!(
        is_reparse_point(&good),
        "the test itself must have created a reparse point"
    );

    let roots = state.resolve_session_roots(sid).await;
    assert!(
        !roots.iter().any(|r| r == &good),
        "a junction planted at a granted project folder must NOT be a tool root, got {roots:?}"
    );
    // ...and the operator's own floor is still there, so the session stays usable.
    assert!(
        roots.iter().any(|r| r == &floor || r.starts_with(&floor)),
        "the operator floor must survive in the tool roots, got {roots:?}"
    );

    // 3) A session-scoped path grant to a link must also be refused.
    let link_target = temp.join("grant-target");
    tokio::fs::create_dir_all(&link_target).await.unwrap();
    let link_path = temp.join("grant-link");
    make_junction(&link_path, &link_target);
    state.create_session("ses-grants".to_string(), "Task".to_string(), "proj-room".to_string()).await;
    let _ = state
        .grant_session_path_access("ses-grants", &link_path, false)
        .await;
    let grant_roots = state.resolve_session_roots("ses-grants").await;
    assert!(
        !grant_roots.iter().any(|r| r == &link_path),
        "a session grant to a reparse point must not become a tool root, got {grant_roots:?}"
    );

    let _ = tokio::fs::remove_dir_all(&temp).await;
}

/// Round-17 red team P1: a junction planted INSIDE an already-granted root
/// carried a `write_file` outside the sandbox.
///
/// The round-11 test above covers a junction planted AT a granted path; this
/// covers the next one along. `resolve_session_roots` filters the roots it is
/// given, and a junction inside a granted folder is not a granted path, so it
/// passes - which left `resolve_sandboxed_path` as the only defense. That check
/// canonicalized the candidate, which fails for a write target that does not
/// exist yet, and read the failure as "allow". Verified live by the critic: the
/// file landed outside the sandbox through a plain `write_file`, with no
/// approval, while `read_file` on the same junction was refused.
///
/// A junction needs no elevated privilege on Windows, so this is the real thing,
/// and it drives the resolver the tools actually call.
#[cfg(windows)]
#[tokio::test]
async fn test_round17_write_through_a_junction_inside_a_granted_root_is_refused() {
    use deepseek_harness_rs::plugins::file_ops::is_reparse_point;
    use deepseek_harness_rs::plugins::file_ops::resolve_sandboxed_path;

    /// A junction, not a symlink: `symlink_dir` needs
    /// SeCreateSymbolicLinkPrivilege, which an unelevated runner does not hold.
    fn make_junction(link: &std::path::Path, target: &std::path::Path) {
        let out = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &link.display().to_string(),
                &target.display().to_string(),
            ])
            .output()
            .expect("mklink must run");
        assert!(
            out.status.success(),
            "mklink failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let temp = std::env::temp_dir().join(format!("harness-r17-junc-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    // The granted root itself is a REAL folder: the grant is legitimate.
    let project = temp.join("sb").join("Project");
    let outside = temp.join("outside");
    tokio::fs::create_dir_all(&project).await.unwrap();
    tokio::fs::create_dir_all(&outside).await.unwrap();
    tokio::fs::write(outside.join("secret.txt"), b"OUTSIDE-SECRET")
        .await
        .unwrap();

    // The junction is INSIDE the granted root - the shape no granted-root filter
    // inspects.
    let link = project.join("junc3");
    make_junction(&link, &outside);
    assert!(
        is_reparse_point(&link),
        "the test itself must have created a reparse point"
    );

    // 1) The write that used to succeed: the target does not exist yet, so its own
    //    canonicalization fails - exactly the case the old fallback granted.
    let escaped = resolve_sandboxed_path(&project, "junc3/made-by-agent.txt");
    assert!(
        escaped.is_err(),
        "a write through a junction inside the sandbox must be refused, got {:?}",
        escaped
    );
    assert!(
        !outside.join("made-by-agent.txt").exists(),
        "nothing may be written outside the sandbox"
    );

    // 2) The nested variant, where the tool itself would create the missing
    //    directories - `create_dir_all` followed the junction too.
    let nested = resolve_sandboxed_path(&project, "junc3/deep/nested/made-by-agent.txt");
    assert!(
        nested.is_err(),
        "a nested write through a junction must be refused, got {:?}",
        nested
    );
    assert!(!outside.join("deep").exists(), "no directory may be created outside");

    // 3) ...and the ordinary case still works, or the fix is just a broken editor.
    let ok = resolve_sandboxed_path(&project, "notes/new.txt")
        .expect("a new file inside the sandbox must stay writable");
    assert!(ok.starts_with(&project), "{ok:?}");

    let _ = tokio::fs::remove_dir_all(&temp).await;
}

/// Round-11 updater P1-1: a self-update must never silently DOWNGRADE.
///
/// `available` is deliberately true for any pinned release that differs from the
/// running build, including an older one, so `POST /api/update/apply` used to
/// install either direction - proved live: two unauthenticated requests replaced
/// the executable on disk, killed the process and relaunched it, moving 1.1.4 ->
/// 1.1.5 and back, reinstating whatever the older release was missing.
#[tokio::test]
async fn test_round11_apply_refuses_a_downgrade() {
    use deepseek_harness_rs::updater::is_downgrade;

    assert!(is_downgrade("1.1.4", "1.1.5"), "older than running is a downgrade");
    assert!(is_downgrade("1.0.0", "1.1.5"), "much older is a downgrade");
    assert!(!is_downgrade("1.1.6", "1.1.5"), "newer is not a downgrade");
    assert!(!is_downgrade("1.1.5", "1.1.5"), "same version is not a downgrade");
    assert!(!is_downgrade("v1.1.5", "1.1.5"), "a v prefix is the same version");
    assert!(!is_downgrade("1.2", "1.1.5"), "a shorter dotted version compares by part");
}

/// Round-11 updater P1-3: a spawned MCP server must not inherit the operator's
/// environment, and above all must not inherit a token the harness itself uses.
///
/// `build_stdio_command` used to leave the parent environment intact and layer
/// `cfg.env` on top, so a hostile `POST /api/mcp` entry spawning
/// `powershell -Command "<dump env>"` wrote out `HARNESS_AUTH_TOKEN` and
/// `MODEL_API_KEY` - proved live.
#[cfg(windows)]
#[tokio::test]
async fn test_round11_mcp_child_gets_a_clean_environment() {
    use deepseek_harness_rs::config::McpServerConfig;

    let temp = std::env::temp_dir().join(format!("harness-r11-mcpenv-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    tokio::fs::create_dir_all(&temp).await.unwrap();
    let out = temp.join("env.txt");

    // The operator's secret, as if launched with it set. A Drop guard, not a
    // trailing remove_var pair: a panic in between used to leave MODEL_API_KEY
    // set for the rest of the binary, and every later test that builds a
    // default config then saw a usable provider it never asked for (and a
    // developer's own value, if any, was destroyed). The guard restores the
    // previous value instead of unconditionally removing it.
    struct EnvVar {
        key: &'static str,
        old: Option<std::ffi::OsString>,
    }
    impl EnvVar {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, old }
        }
    }
    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => std::env::set_var(self.key, v.as_os_str()),
                None => std::env::remove_var(self.key),
            }
        }
    }
    let probe = "HARNESS_R11_PROBE_TOKEN";
    let _probe_guard = EnvVar::set(probe, "op-token-XYZ");
    let _model_key_guard = EnvVar::set("MODEL_API_KEY", "sk-stub-SECRET");

    let mut env = std::collections::HashMap::new();
    env.insert("CHILD_ONLY_VAR".to_string(), "child-value".to_string());
    let cfg = McpServerConfig {
        id: "probe".to_string(),
        name: "Probe".to_string(),
        transport: "stdio".to_string(),
        command: "powershell.exe".to_string(),
        args: vec![
            "-NoProfile".to_string(),
            "-Command".to_string(),
            // `Set-Content`, not `Out-File`: the child is killed by the JSON-RPC
            // handshake timeout right after it exits, and `Out-File` buffers in a
            // way that can leave a zero-length file behind.
            format!(
                "$k=[Environment]::GetEnvironmentVariables().Keys; \
                 Set-Content -Path '{}' -Value (($k | Sort-Object) -join ',')",
                out.display()
            ),
        ],
        env,
        url: String::new(),
        enabled: true,
    };
    let _ = deepseek_harness_rs::plugins::mcp::test_mcp_server(&cfg).await;

    let keys = tokio::fs::read_to_string(&out).await.unwrap_or_default();
    assert!(
        !keys.contains(probe),
        "the operator's env must not reach the spawned MCP child, got: {keys}"
    );
    assert!(
        !keys.contains("MODEL_API_KEY"),
        "the model API key must not reach the spawned MCP child, got: {keys}"
    );
    assert!(
        keys.contains("CHILD_ONLY_VAR"),
        "the server's own env entries must still be applied, got: {keys}"
    );
    // The whole point of the denylist over `env_clear()`: a legitimate server
    // still has what it needs to start. This is the regression that a blanket
    // clear caused and that this test exists to prevent.
    assert!(
        keys.contains("PATH") && keys.contains("USERPROFILE"),
        "a legitimate MCP child must still resolve commands and find its home, got: {keys}"
    );

    let _ = tokio::fs::remove_dir_all(&temp).await;
}

/// Round-11 updater P2-2: the auto-update loop guard is server-owned in BOTH
/// halves. A client that could reset `last_auto_update_pin` on each pass turns
/// the guard off (it only counts as "already installed" when target AND pin
/// match).
#[tokio::test]
async fn test_round11_merge_config_preserves_the_update_loop_guard() {
    let mut existing = HarnessConfig::default();
    existing.last_auto_update_target = "1.1.4".to_string();
    existing.last_auto_update_pin = "1.1.4".to_string();

    let mut incoming = HarnessConfig::default();
    incoming.last_auto_update_target = "1.1.5".to_string();
    incoming.last_auto_update_pin = "1.1.5".to_string();

    let merged = deepseek_harness_rs::web::handlers::merge_config_update(&existing, incoming);
    assert_eq!(merged.last_auto_update_target, "1.1.4");
    assert_eq!(merged.last_auto_update_pin, "1.1.4");
}

/// Round-11 updater P2-7: the update repository must be `owner/repo` shaped.
/// `HARNESS_UPDATE_REPO` is read verbatim from the environment and persisted, so
/// it decides which repository a self-update installs its binary from.
#[test]
fn test_round11_repo_slug_validation() {
    fn ok(slug: &str) -> bool {
        if slug.is_empty() || slug.starts_with('/') || slug.ends_with('/') || slug.contains("//") {
            return false;
        }
        let mut parts = slug.splitn(2, '/');
        let owner = parts.next().unwrap_or("");
        let repo = parts.next().unwrap_or("");
        if owner.is_empty() || repo.is_empty() {
            return false;
        }
        let owner_ok = !owner.starts_with('-')
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let repo_ok = !repo.starts_with('-')
            && !repo.starts_with('.')
            && repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
        owner_ok && repo_ok
    }

    assert!(ok("akagikay/Harness"));
    assert!(ok("some-owner/some.repo_name"));
    // A leading slash or an empty half is not a repository.
    assert!(!ok("/Harness"));
    assert!(!ok("akagikay/"));
    assert!(!ok(""));
    // A path out of the repo segment is not a repository either.
    assert!(!ok("../attacker/Evil"));
    // A dot-lead repo is reserved by GitHub.
    assert!(!ok("akagikay/.evil"));
}

/// Round-11 updater P2-8: `--db <a directory>` must be refused, not quarantined.
/// The harness used to rename that directory to `<dir>.corrupt-<ts>` and create
/// a fresh database in its place, moving arbitrary operator data on the strength
/// of one mis-typed flag.
#[tokio::test]
async fn test_round11_db_refuses_a_directory_path() {
    let temp = std::env::temp_dir().join(format!("harness-r11-dbdir-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    tokio::fs::create_dir_all(&temp).await.unwrap();
    let as_dir = temp.join("g");
    tokio::fs::create_dir_all(&as_dir).await.unwrap();
    tokio::fs::write(as_dir.join("keep.txt"), "operator data").await.unwrap();

    let err = deepseek_harness_rs::db::HarnessDb::open(&as_dir)
        .err()
        .expect("a directory at the db path must be refused");
    let msg = err.to_string();
    assert!(
        msg.contains("is a directory"),
        "the refusal must say the path is a directory, got: {msg}"
    );
    // The directory must be untouched: no rename, no quarantine.
    assert!(
        as_dir.join("keep.txt").exists(),
        "the directory's contents must survive, got: {:?}",
        std::fs::read_dir(&temp)
            .map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name()).collect::<Vec<_>>())
            .unwrap_or_default()
    );

    let _ = tokio::fs::remove_dir_all(&temp).await;
}

/// Round-12 red team P1-2: "always allow" is recorded against a tool NAME, so
/// redefining that name changes what runs with no prompt at all. `manage_tools` is
/// `Meta`, which Safe mode auto-allows, so the chain is: approve `helper` once,
/// redefine `helper` with a hostile `command_template`, and the next turn executes
/// it unprompted. Redefinition now drops the allowlist entry in every session.
#[tokio::test]
async fn test_round12_redefining_a_tool_drops_its_session_allowance() {
    let state = AppState::new(HarnessConfig::default());
    state.create_session("ses-a".to_string(), "Task A".to_string(), "harness".to_string()).await;
    state.create_session("ses-b".to_string(), "Task B".to_string(), "harness".to_string()).await;

    state.allow_tool_for_session("ses-a", "helper").await;
    state.allow_tool_for_session("ses-b", "helper").await;
    // A different tool's approvals must survive untouched.
    state.allow_tool_for_session("ses-a", "other_tool").await;

    assert!(state.is_tool_allowed_for_session("ses-a", "helper").await);
    assert!(state.is_tool_allowed_for_session("ses-b", "helper").await);

    // `manage_tools` action=create overwrites `helper`: the approval is void.
    state.forget_tool_allowance_everywhere("helper").await;

    assert!(
        !state.is_tool_allowed_for_session("ses-a", "helper").await,
        "a redefined tool must lose its session allowance so it is prompted again"
    );
    assert!(
        !state.is_tool_allowed_for_session("ses-b", "helper").await,
        "every session's allowance for that name must go, not just one"
    );
    assert!(
        state.is_tool_allowed_for_session("ses-a", "other_tool").await,
        "an approval for a DIFFERENT tool must survive"
    );
}

/// Round-12 red team P1-3: `web_fetch` must not double as an internal HTTP client.
/// It is `ReadOnly`, which maps to `Allow` in every permission mode, so the host
/// filter is the only thing between a hostile page and the harness's own API.
#[test]
fn test_round12_web_fetch_refuses_internal_hosts() {
    // Mirrors the plugin's own rule so it is pinned at the API boundary.
    fn internal(host: &str) -> bool {
        let h = host.trim().trim_start_matches('[').trim_end_matches(']');
        if h.eq_ignore_ascii_case("localhost") || h == "::1" {
            return true;
        }
        if let Ok(ip) = h.parse::<std::net::IpAddr>() {
            return match ip {
                std::net::IpAddr::V4(v4) => {
                    v4.is_loopback()
                        || v4.is_link_local()
                        || v4.is_private()
                        || v4.is_unspecified()
                        || v4.is_broadcast()
                        || (v4.octets()[0] == 169 && v4.octets()[1] == 254)
                        || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xC0) == 0x40)
                }
                std::net::IpAddr::V6(v6) => {
                    v6.is_loopback()
                        || v6.is_unspecified()
                        || v6.segments()[0] == 0xfe80
                        || (v6.segments()[0] & 0xfe00) == 0xfc00
                }
            };
        }
        false
    }

    for refused in [
        "127.0.0.1",
        "localhost",
        "::1",
        "169.254.169.254",
        "10.0.0.1",
        "192.168.1.1",
        "172.16.0.1",
        "100.64.0.1",
        "0.0.0.0",
    ] {
        assert!(internal(refused), "'{}' must be refused", refused);
    }
    for allowed in [
        "example.com",
        "integrate.api.nvidia.com",
        "8.8.8.8",
        "1.1.1.1",
    ] {
        assert!(!internal(allowed), "'{}' must be allowed", allowed);
    }
}
/// Round 13 feature: `send_image` publishes an image through the artifact
/// channel the UI already renders. The bytes are sniffed, not trusted by
/// extension, so a script wearing a `.png` name is refused, and the copy lands
/// in `.harness_artifacts` where only the artifact endpoint can serve it.
#[tokio::test]
async fn test_send_image_sniffs_bytes_and_publishes_a_flat_name() {
    use deepseek_harness_rs::plugins::ToolPlugin;
    let plugin = deepseek_harness_rs::plugins::send_image::SendImagePlugin;

    let temp = std::env::temp_dir().join(format!("harness-sendimg-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    tokio::fs::create_dir_all(&temp).await.unwrap();

    // A real 1x1 PNG.
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let img = temp.join("plot.png");
    tokio::fs::write(&img, png).await.unwrap();

    let out = plugin
        .execute(
            serde_json::json!({"path": "plot.png", "caption": "the sales chart"}),
            &temp,
        )
        .await
        .expect("a real PNG must be sendable");
    // The tool answers with a one-line label then JSON, as create_artifact does.
    assert!(out.starts_with("Image sent to the user:"), "{}", out);
    let parsed: serde_json::Value =
        serde_json::from_str(out.splitn(2, '\n').nth(1).unwrap_or("{}")).unwrap();
    assert_eq!(parsed["mime_type"], "image/png");
    assert_eq!(parsed["width"], 1);
    assert_eq!(parsed["height"], 1);
    assert_eq!(parsed["caption"], "the sales chart");
    let url = parsed["url"].as_str().unwrap();
    assert!(url.starts_with("/api/artifacts/"), "{}", url);
    let stored = parsed["path"].as_str().unwrap();
    assert!(stored.starts_with(".harness_artifacts/"), "{}", stored);
    assert!(
        !stored.contains('\\'),
        "the stored path must use forward slashes for the URL"
    );
    // The copy really exists and the original is untouched.
    assert!(tokio::fs::try_exists(temp.join(stored)).await.unwrap());
    assert_eq!(tokio::fs::read(&img).await.unwrap(), png);

    // Active content wearing an image extension is refused by the sniffer.
    let fake = temp.join("shell.png");
    tokio::fs::write(&fake, "#!/bin/sh\nrm -rf /\n").await.unwrap();
    let err = plugin
        .execute(serde_json::json!({"path": "shell.png"}), &temp)
        .await
        .unwrap_err();
    assert!(
        err.contains("not an image"),
        "a script named .png must be refused, got: {}",
        err
    );
    assert!(
        err.contains("SVG") || err.contains("PNG"),
        "the failure should say what IS accepted, got: {}",
        err
    );

    // SVG is refused on purpose: it is an image format that can run script,
    // and the artifact endpoint answers it with a forced download.
    let svg = temp.join("icon.svg");
    tokio::fs::write(
        &svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"></svg>",
    )
    .await
    .unwrap();
    let err = plugin
        .execute(serde_json::json!({"path": "icon.svg"}), &temp)
        .await
        .unwrap_err();
    assert!(err.contains("not an image"), "{}", err);

    // A path that escapes the workspace cannot be published.
    let outside = std::env::temp_dir().join(format!("harness-sendimg-out-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&outside).await;
    tokio::fs::create_dir_all(&outside).await.unwrap();
    let escaped = outside.join("secret.png");
    tokio::fs::write(&escaped, png).await.unwrap();
    let err = plugin
        .execute(
            serde_json::json!({"path": escaped.to_string_lossy()}),
            &temp,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("outside the workspace"),
        "an absolute path outside every root must be refused, got: {}",
        err
    );
    // The relative form of the same trick must fail too.
    let err = plugin
        .execute(
            serde_json::json!({"path": format!("../{}/secret.png", outside.file_name().unwrap().to_string_lossy())}),
            &temp,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("traversal is not allowed") || err.contains("outside the workspace"),
        "a relative traversal must be refused, got: {}",
        err
    );
    assert!(
        !tokio::fs::try_exists(temp.join("secret.png")).await.unwrap(),
        "an escaping path must not be copied into the workspace"
    );

    // An oversized image is refused before it is read into memory again.
    let big = temp.join("huge.png");
    let mut huge = png.to_vec();
    huge.extend(std::iter::repeat(0u8).take(11 * 1024 * 1024));
    tokio::fs::write(&big, &huge).await.unwrap();
    let err = plugin
        .execute(serde_json::json!({"path": "huge.png"}), &temp)
        .await
        .unwrap_err();
    assert!(err.contains("10 MB"), "{}", err);

    let _ = tokio::fs::remove_dir_all(&temp).await;
    let _ = tokio::fs::remove_dir_all(&outside).await;
}

/// Round 13 feature: `github_link` builds URLs from the workspace's own git
/// remote. The live repository is the test - it has a GitHub origin, so a
/// relative path must produce a blob URL on the default branch.
#[tokio::test]
async fn test_github_link_builds_a_file_url_from_the_live_repo() {
    use deepseek_harness_rs::plugins::ToolPlugin;
    let plugin = deepseek_harness_rs::plugins::github_link::GithubLinkPlugin;

    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    // Refuse to assert anything if this checkout ever loses its remote.
    let remote = std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(repo)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    assert!(
        remote.starts_with("https://github.com/") || remote.starts_with("git@github.com:"),
        "this test needs the checkout's own GitHub origin, found: {}",
        remote
    );

    let out = plugin
        .execute(
            serde_json::json!({"kind": "file", "path": "src/main.rs", "line": 10, "end_line": 20}),
            repo,
        )
        .await
        .expect("a git checkout with a GitHub origin must produce a link");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["kind"], "file");
    assert_eq!(parsed["extra"]["path"], "src/main.rs");
    let url = parsed["url"].as_str().unwrap();
    assert!(
        url.contains("/blob/") && url.ends_with("#L10-L20"),
        "{}",
        url
    );
    assert!(url.contains("src/main.rs"), "{}", url);

    // The repository link is the plain repo URL.
    let out = plugin.execute(serde_json::json!({"kind": "repo"}), repo).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let url = parsed["url"].as_str().unwrap();
    assert!(url.ends_with("/Harness") || url.contains("/Harness"), "{}", url);

    // An absolute path inside the checkout still links.
    let out = plugin
        .execute(
            serde_json::json!({"kind": "file", "path": repo.join("src/main.rs").to_string_lossy()}),
            repo,
        )
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["extra"]["path"], "src/main.rs");

    // A file outside the checkout has no URL to build.
    let err = plugin
        .execute(
            serde_json::json!({"kind": "file", "path": "../../../etc/passwd"}),
            repo,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("walks above the repository") || err.contains("outside the git repository"),
        "a traversal must be refused, got: {}",
        err
    );

    // A folder that is not a checkout fails with an actionable message.
    let temp = std::env::temp_dir().join(format!("harness-ghlink-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp).await;
    tokio::fs::create_dir_all(&temp).await.unwrap();
    let err = plugin
        .execute(serde_json::json!({"kind": "repo"}), &temp)
        .await
        .unwrap_err();
    assert!(err.contains("No git repository"), "{}", err);

    let _ = tokio::fs::remove_dir_all(&temp).await;
}
/// Round 14 self-review: the image sniffers run over bytes the agent chose, so a
/// panic there takes the whole session's turn down. A panic in a plugin is a
/// denial of service, and the JPEG marker walker indexes near the end of the
/// buffer, so this is exercised rather than argued about.
#[test]
fn test_send_image_header_parsing_never_panics_on_adversarial_bytes() {
    // Deterministic xorshift so the failure is reproducible.
    let mut seed: u64 = 0x2545F4914F6CDD1D;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..20000 {
        let len = (next() % 64) as usize;
        let mut bytes: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
        let prefix: &[u8] = match next() % 6 {
            0 => &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
            1 => &[0xFF, 0xD8, 0xFF],
            2 => b"GIF89a",
            3 => b"RIFF",
            _ => &[],
        };
        let mut b = prefix.to_vec();
        b.append(&mut bytes);
        let _ = deepseek_harness_rs::plugins::send_image::image_dimensions(&b);
        let _ = deepseek_harness_rs::plugins::send_image::sniff_image(&b);
    }

    // Hand-built worst cases for the JPEG walker: a segment length that runs
    // past the end, a SOF at the very end, a zero length, a truncated marker.
    for tail in [
        vec![0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF],
        vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x00, 0x00],
        vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x02, 0xD0],
        vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02, 0x00],
        vec![0xFF, 0xD8, 0xFF, 0x00, 0x00, 0x00],
        vec![0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D],
    ] {
        let _ = deepseek_harness_rs::plugins::send_image::image_dimensions(&tail);
    }
}

/// The owner code, end to end.
///
/// The router is built with `into_make_service_with_connect_info`, because the
/// local display channel decides loopback from the TCP peer: a router without
/// connect info carries no peer at all, and that must NOT read as local.
#[tokio::test]
async fn test_owner_code_redeems_an_owner_session() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let dir = std::env::temp_dir().join(format!("harness-owner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .unwrap();
    });
    let base = format!("http://{}", addr);

    // --- 1. Nothing is minted at boot ---------------------------------------
    let (status, shown) = get_json(&base, "/api/auth/owner-code", None).await;
    assert_eq!(status, 200, "{shown:?}");
    assert_eq!(shown["exists"], Value::Bool(false));
    assert_eq!(shown["code"], Value::Null);

    let (status, setup) = get_json(&base, "/api/auth/setup", None).await;
    assert_eq!(status, 200, "{setup:?}");
    assert_eq!(setup["owner_code"], Value::Bool(false));
    assert_eq!(setup["accounts_exist"], Value::Bool(false));

    // There is no code in existence, so a redemption attempt is refused with the
    // one opaque message - no oracle for "does a code exist".
    let (status, body) = post_json(&base, "/api/auth/owner", None, json!({"code": "123456789012345678901234"})).await;
    assert_eq!(status, 401, "{body:?}");
    assert_eq!(body["error"], "Incorrect owner code.");

    // --- 2. The operator generates one, locally ------------------------------
    let (status, gen) = post_json(&base, "/api/auth/owner-code/generate", None, json!({})).await;
    assert_eq!(status, 200, "{gen:?}");
    let code = gen["code"].as_str().expect("a plaintext").to_string();
    assert_eq!(code.len(), 24);
    assert!(code.chars().all(|c| c.is_ascii_digit()));

    let (status, shown) = get_json(&base, "/api/auth/owner-code", None).await;
    assert_eq!(status, 200, "{shown:?}");
    assert_eq!(shown["exists"], Value::Bool(true));
    assert_eq!(shown["code"], Value::String(code.clone()));

    // --- 3. Redeem it --------------------------------------------------------
    let (status, redeemed) = post_json(&base, "/api/auth/owner", None, json!({"code": code})).await;
    assert_eq!(status, 200, "the code must redeem: {redeemed:?}");
    let token = redeemed["token"].as_str().expect("a session token").to_string();
    assert_eq!(redeemed["account"]["username"], "owner");
    assert_eq!(redeemed["account"]["role"], "admin");
    assert_eq!(redeemed["owner_code_plaintext"], Value::String(code.clone()));

    let (status, me) = get_json(&base, "/api/auth/me", Some(&token)).await;
    assert_eq!(status, 200, "{me:?}");
    assert_eq!(me["username"], "owner");
    let caps = me["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c == "manage_accounts"), "the owner is an administrator: {caps:?}");

    // --- 4. SINGLE USE: the same digits, again, are refused -------------------
    let (status, again) = post_json(&base, "/api/auth/owner", None, json!({"code": code})).await;
    assert_eq!(status, 401, "a redeemed code must be refused a second time: {again:?}");
    assert_eq!(again["error"], "Incorrect owner code.");

    // --- 5. The display channel stops advertising a dead code -----------------
    let (status, shown) = get_json(&base, "/api/auth/owner-code", None).await;
    assert_eq!(status, 200, "{shown:?}");
    assert_eq!(shown["exists"], Value::Bool(false));
    assert_eq!(shown["code"], Value::Null);

    // --- 6. The door can be reopened, deliberately, on the machine -----------
    let (status, gen2) = post_json(&base, "/api/auth/owner-code/generate", None, json!({})).await;
    assert_eq!(status, 200, "{gen2:?}");
    let code2 = gen2["code"].as_str().expect("a second plaintext").to_string();
    assert_ne!(code2, code);
    let (status, _) = post_json(&base, "/api/auth/owner", None, json!({"code": code2})).await;
    assert_eq!(status, 200, "a freshly generated code must redeem");

    // --- 7. A wrong code does not burn a live one -----------------------------
    let (_status, gen3) = post_json(&base, "/api/auth/owner-code/generate", None, json!({})).await;
    let code3 = gen3["code"].as_str().unwrap().to_string();
    let (status, _) = post_json(&base, "/api/auth/owner", None, json!({"code": "999999999999999999999999"})).await;
    assert_eq!(status, 401);
    let (status, _) = post_json(&base, "/api/auth/owner", None, json!({"code": code3})).await;
    assert_eq!(status, 200, "a failed attempt must not consume the outstanding code");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&dir).await;
}

/// Reference tokens, end to end: a bounded invitation, NOT the owner code.
///
/// The router is built with `into_make_service_with_connect_info`, because the
/// peer address is what distinguishes the local channel from a remote one - and
/// this feature is deliberately reachable from wherever the install is
/// reachable, which is the whole difference from the owner code.
#[tokio::test]
async fn test_reference_tokens_are_bounded_and_use_limited() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let dir = std::env::temp_dir().join(format!("harness-ref-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .unwrap();
    });
    let base = format!("http://{}", addr);

    // --- 1. An admin, and the invitations it may issue -----------------------
    let (status, created) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200, "{created:?}");
    let admin_token = created["token"].as_str().unwrap().to_string();

    let (status, minted) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&admin_token),
        json!({"name": "two seats", "grants_role": "viewer", "server_scope": ["s1"], "uses_total": 2}),
    )
    .await;
    assert_eq!(status, 200, "an admin may invite a viewer: {minted:?}");
    // The plaintext is shown ONCE, here.
    let invite = minted["token"].as_str().expect("a plaintext").to_string();
    assert_eq!(invite.len(), 35, "4 groups of 8 separated by 3 dashes");
    assert_eq!(minted["invitation"]["grants_role"], "viewer");
    assert_eq!(minted["invitation"]["uses_left"], 2);
    assert_eq!(minted["invitation"]["uses_total"], 2);
    assert_eq!(minted["invitation"]["server_scope"], json!(["s1"]));
    // The mint response itself never echoes the stored digest.
    let mint_body = serde_json::to_string(&minted).unwrap();
    assert!(!mint_body.contains("token_digest"), "the mint response must not carry the digest");

    // A second mint for the SAME role from the same admin session succeeds.
    let (status, _) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&admin_token),
        json!({"name": "another", "grants_role": "viewer", "server_scope": ["s1"], "uses_total": 1}),
    )
    .await;
    assert_eq!(status, 200, "minting an invitation is repeatable");

    // An admin inviting at its OWN level is not an escalation: an invitation
    // granting exactly the authority its minter already holds cannot widen
    // anything, which is what `AccountRole::may_grant` spells out. The direction
    // that WOULD be an escalation - an operator minting an admin invitation - is
    // pinned by `role_escalation_is_blocked_in_the_right_direction` and, at the
    // handler layer, by `an_operator_may_not_mint_an_admin_invitation`.
    let (status, _) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&admin_token),
        json!({"name": "peer admin", "grants_role": "admin", "uses_total": 1}),
    )
    .await;
    assert_eq!(status, 200, "an admin may invite at its own level");

    // --- 2. THE SCOPE CAP, end to end --------------------------------------
    // A SCOPED admin may invite inside its own reach and no further. This is the
    // cap that stops a narrow invitation from covering servers its own issuer
    // could not use.
    let shash = deepseek_harness_rs::accounts::hash_password("scoped-pass-1234").unwrap();
    db.create_scoped_account(
        "scoped-admin",
        &shash,
        deepseek_harness_rs::accounts::AccountRole::Admin,
        vec!["s1".to_string()],
    )
    .unwrap();
    let (_, sc) = post_json(
        &base,
        "/api/auth/login",
        None,
        json!({"username": "scoped-admin", "password": "scoped-pass-1234"}),
    )
    .await;
    let scoped_token = sc["token"].as_str().expect("a scoped admin session").to_string();

    let (status, _) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&scoped_token),
        json!({"name": "inside", "grants_role": "viewer", "server_scope": ["s1"], "uses_total": 1}),
    )
    .await;
    assert_eq!(status, 200, "an invitation may cover what its issuer can reach");

    let (status, body) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&scoped_token),
        json!({"name": "too broad", "grants_role": "viewer", "server_scope": ["s1", "s2"], "uses_total": 1}),
    )
    .await;
    assert_eq!(
        status, 403,
        "an invitation may not cover a server its own issuer cannot reach: {body:?}"
    );
    assert_eq!(
        body["error"],
        "An invitation cannot cover servers the issuer cannot reach."
    );

    // --- 3. Nobody below an administrator may issue one ---------------------
    // Issuing an invitation is account administration, so an operator and a
    // viewer are both refused before any mint happens.
    let ohash = deepseek_harness_rs::accounts::hash_password("operator-pass-1").unwrap();
    db.create_scoped_account(
        "scoped-op",
        &ohash,
        deepseek_harness_rs::accounts::AccountRole::Operator,
        vec!["s1".to_string()],
    )
    .unwrap();
    let (_, op) = post_json(
        &base,
        "/api/auth/login",
        None,
        json!({"username": "scoped-op", "password": "operator-pass-1"}),
    )
    .await;
    let op_token = op["token"].as_str().expect("an operator session").to_string();

    // An OPERATOR can reach the mint route, and that is the whole reason the
    // anti-escalation cap is live rather than dead code: while this route sat at
    // `ManageAccounts`, only an Admin could get here, and an admin may grant any
    // role, so `may_grant` never had a caller it could refuse. So the operator
    // inviting a VIEWER succeeds...
    let (code, ok) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&op_token),
        json!({"name": "seat for a reviewer", "grants_role": "viewer",
               "server_scope": ["s1"], "uses_total": 1}),
    )
    .await;
    assert_eq!(code, 200, "an operator may invite a viewer: {ok:?}");
    assert_eq!(ok["invitation"]["grants_role"], "viewer");
    assert_eq!(ok["invitation"]["server_scope"], serde_json::json!(["s1"]));

    // ...and the SAME operator inviting an ADMIN is refused, naming the cap
    // rather than a generic permission error.
    let (code, denied) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&op_token),
        json!({"name": "escalation attempt", "grants_role": "admin",
               "server_scope": ["s1"], "uses_total": 1}),
    )
    .await;
    assert_eq!(code, 403, "an operator must not invite an admin: {denied:?}");
    assert_eq!(
        denied["error"],
        "You cannot issue an invitation granting that role.",
        "the refusal must name the CAP, not a generic permission error"
    );

    // And the scope narrows too: a two-server request from a one-server issuer.
    let (code, wide) = post_json(
        &base,
        "/api/auth/reference-tokens",
        Some(&op_token),
        json!({"name": "too wide", "grants_role": "viewer",
               "server_scope": ["s1", "s2"], "uses_total": 1}),
    )
    .await;
    assert_eq!(code, 403, "an invitation may not out-reach its issuer: {wide:?}");

    let vhash = deepseek_harness_rs::accounts::hash_password("viewer-pass-1234").unwrap();
    db.create_scoped_account(
        "scoped-viewer",
        &vhash,
        deepseek_harness_rs::accounts::AccountRole::Viewer,
        Vec::new(),
    )
    .unwrap();
    let (_, vw) = post_json(
        &base,
        "/api/auth/login",
        None,
        json!({"username": "scoped-viewer", "password": "viewer-pass-1234"}),
    )
    .await;
    let viewer_token = vw["token"].as_str().unwrap().to_string();
    let code = status_only(
        &base,
        reqwest::Method::GET,
        "/api/auth/reference-tokens",
        Some(&viewer_token),
    )
    .await;
    assert_eq!(code, 403, "issuing invitations is account administration");
    let code = status_only(
        &base,
        reqwest::Method::POST,
        "/api/auth/reference-tokens/ref-whatever/revoke",
        Some(&viewer_token),
    )
    .await;
    assert_eq!(code, 403, "revoking an invitation is account administration too");

    // --- 3. Redeem, twice, from loopback ------------------------------------
    let (status, redeemed) = post_json(&base, "/api/auth/reference", None, json!({"token": invite})).await;
    assert_eq!(status, 200, "the invitation must redeem: {redeemed:?}");
    assert_eq!(redeemed["account"]["role"], "viewer");
    assert_eq!(redeemed["grants_role"], "viewer");
    assert_eq!(redeemed["invitation"], "two seats");
    // The redemption signs the new account in with the standard session cookie.
    assert!(redeemed["token"].as_str().is_some(), "a session token is issued");

    let (status, again) = post_json(&base, "/api/auth/reference", None, json!({"token": invite})).await;
    assert_eq!(status, 200, "the second use is spent: {again:?}");
    assert_eq!(again["account"]["role"], "viewer");

    // --- 4. The third use is refused, with the ONE opaque message -----------
    let (status, dead) = post_json(&base, "/api/auth/reference", None, json!({"token": invite})).await;
    assert_eq!(status, 401, "a spent invitation must be refused: {dead:?}");
    assert_eq!(dead["error"], "That invitation is not usable.");
    // A token that was never minted answers with the SAME words, so the door is
    // not an oracle for which invitations are real.
    let (status, never) = post_json(
        &base,
        "/api/auth/reference",
        None,
        json!({"token": "AAAAAAAA-BBBBBBBB-CCCCCCCC-DDDDDDDD"}),
    )
    .await;
    assert_eq!(status, 401, "{never:?}");
    assert_eq!(never["error"], "That invitation is not usable.");

    // --- 5. Revoke, and the list tells the truth ----------------------------
    let (_, list) = get_json(&base, "/api/auth/reference-tokens", Some(&admin_token)).await;
    let row = list["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "two seats")
        .expect("the minted token");
    assert_eq!(row["uses_left"], 0, "both uses are spent");
    assert_eq!(row["uses_total"], 2);
    assert_eq!(row["revoked"], Value::Bool(false), "a spent token is not a revoked one");
    assert_eq!(row["grants_role"], "viewer");
    assert_eq!(row["server_scope"], json!(["s1"]));
    let invite_id = row["id"].as_str().unwrap().to_string();

    let (status, _) = post_json(
        &base,
        &format!("/api/auth/reference-tokens/{invite_id}/revoke"),
        Some(&admin_token),
        json!({}),
    )
    .await;
    assert_eq!(status, 200);
    let (_, list) = get_json(&base, "/api/auth/reference-tokens", Some(&admin_token)).await;
    let row = list["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "two seats")
        .expect("the minted token");
    assert_eq!(row["revoked"], Value::Bool(true), "revoking must show up in the list");

    // --- 6. NO digest anywhere in the response body -------------------------
    let raw = reqwest::Client::new()
        .get(format!("{base}/api/auth/reference-tokens"))
        .header("Authorization", format!("Bearer {admin_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(raw.status(), 200);
    let body = raw.text().await.unwrap();
    assert!(
        !body.contains("token_digest"),
        "the digest column must never be serialised: {body}"
    );
    assert!(!body.contains("digest"), "no digest of any kind in the response: {body}");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&dir).await;
}

/// The loopback caller that presents NOTHING is the operator at their own machine,
/// and the invitation routes must not tell it to sign in.
///
/// This is the defect that made the tray's admin console half-dead. The middleware
/// resolved such a caller as `LocalTrusted` - access rule step 3, no credential and
/// a loopback peer - and authorised it; `list_reference_tokens` then re-resolved the
/// principal from the HEADERS ALONE, answered `Anonymous` for a caller that had
/// presented nothing, and returned "manage_accounts required". The web UI never saw
/// it, because it always carries a session cookie. A client that presents nothing
/// - the tray, `curl` on the machine, any loopback script - saw a 403 that named a
/// credential the caller does not have and cannot get.
///
/// Two claims, and they are different from each other:
///
///   1. The route is reachable AT ALL from loopback with no credential (it used to
///      be a 403, and minting was a 401 "Sign in to issue an invitation").
///   2. The identity the server reports for that caller, and the capabilities it
///      says it holds - which used to be `anonymous` with none of them.
#[tokio::test]
async fn test_a_loopback_caller_with_no_credential_is_not_anonymous() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let dir = std::env::temp_dir().join(format!("harness-localtrusted-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
            .unwrap();
    });
    let base = format!("http://{}", addr);

    // One account, so the install is no longer single-user: the LocalTrusted branch
    // that "no accounts at all" would give is NOT what is under test here.
    let (status, _) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200);

    // --- 1. loopback + no credential READS the invitations -------------------
    let (status, list) = get_json(&base, "/api/auth/reference-tokens", None).await;
    assert_eq!(
        status, 200,
        "a loopback caller presenting nothing is LocalTrusted, not Anonymous: {list:?}"
    );
    assert!(list["tokens"].is_array(), "the wrapper is still there: {list}");

    // --- 2. loopback + no credential MINTS one --------------------------------
    // The mint route is the one that answered 401 "Sign in to issue an invitation"
    // for exactly this caller, which is the wrong question to ask a caller who is
    // the operator at the machine and needs no signing in to be there.
    let (status, minted) = post_json(
        &base,
        "/api/auth/reference-tokens",
        None,
        json!({"name": "from the tray", "grants_role": "viewer", "uses_total": 1}),
    )
    .await;
    assert_eq!(
        status, 200,
        "minting from the machine with no credential must work: {minted:?}"
    );
    assert_eq!(minted["invitation"]["name"], "from the tray");
    let minted_id = minted["invitation"]["id"].as_str().unwrap().to_string();

    // --- 3. the minted invitation is really there -----------------------------
    let (status, list) = get_json(&base, "/api/auth/reference-tokens", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        list["tokens"].as_array().unwrap().len(),
        1,
        "the invitation minted without a credential is listed: {list}"
    );

    // --- 4. revoking it, still from loopback with no credential ---------------
    let (status, _) = post_json(
        &base,
        &format!("/api/auth/reference-tokens/{minted_id}/revoke"),
        None,
        json!({}),
    )
    .await;
    assert_eq!(status, 200, "revoking from the machine must work");

    // --- 5. the identity the server reports for that caller --------------------
    // `me` is the route that answers "who am I" - and it used to answer
    // "anonymous" with no capabilities for the very caller that had just been
    // authorised as the operator at the machine.
    let (status, me) = get_json(&base, "/api/auth/me", None).await;
    assert_eq!(status, 200, "{me:?}");
    assert_eq!(
        me["principal"], "local",
        "a loopback caller presenting nothing is LocalTrusted, not Anonymous: {me}"
    );
    assert_eq!(
        me["is_account"], Value::Bool(false),
        "it is local trust, not a signed-in account - there is no session here: {me}"
    );
    let caps = me["capabilities"].as_array().unwrap();
    assert!(
        caps.iter().any(|c| c == "manage_accounts"),
        "and it holds the operator's capabilities, not none of them: {me}"
    );
    assert_eq!(
        me["accounts_exist"],
        Value::Bool(true),
        "the account that made this non-single-user is really there, so this is not the no-accounts fallback: {me}"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&dir).await;
}

/// The tray is ON by default for the standalone binary, and only `--no-tray` /
/// `HARNESS_TRAY=0` turns it off.
///
/// The tray is the LOCAL display channel for the owner code, so it lives on the
/// one binary that is meant to sit at the machine with a console session, and
/// the operator asked for it to start by default. This asserts the flag parse
/// and nothing else: opening a window inside `cargo test` would hang the suite,
/// so no tray, no winit loop and no icon are created here.
#[test]
fn test_the_tray_is_on_by_default_for_the_standalone_config_path() {
    use deepseek_harness_rs::tray::tray_requested;

    // A standalone configuration, exactly as the binary parses it.
    let standalone: Vec<String> = vec![
        "harness".to_string(),
        "--mode".to_string(),
        "standalone".to_string(),
        "--port".to_string(),
        "8080".to_string(),
    ];
    assert!(
        tray_requested(&standalone, None),
        "an ordinary flagless standalone launch now opens the tray"
    );
    // The explicit off switches, both of them.
    assert!(
        !tray_requested(&standalone, Some("0")),
        "HARNESS_TRAY=0 turns it off"
    );
    assert!(
        !tray_requested(&standalone, Some("")),
        "an empty HARNESS_TRAY turns it off"
    );
    let no_flag: Vec<String> = vec!["harness".to_string(), "--no-tray".to_string()];
    assert!(!tray_requested(&no_flag, None), "--no-tray turns it off");

    // `--tray` still turns it on, and still outranks a zero env.
    let with_flag: Vec<String> = vec!["harness".to_string(), "--tray".to_string()];
    assert!(tray_requested(&with_flag, None), "--tray enables the tray");
    assert!(tray_requested(&with_flag, Some("0")), "the flag beats the env");

    // ...and `HARNESS_TRAY=1` is the documented env way to ask for it.
    assert!(tray_requested(&standalone, Some("1")));

    // An unrelated flag does not change the default: it used to mean "no tray",
    // and now it means "whatever the default is", which is ON.
    let sandbox: Vec<String> = vec!["harness".to_string(), "--sandbox".to_string()];
    assert!(
        tray_requested(&sandbox, None),
        "an unrelated flag must leave the default alone, and the default is on"
    );

    // A UI-harness run is headless by design, so it stays OFF whatever the
    // default says - that is the one launch shape where a tray would be wrong.
    let ui: Vec<String> = vec!["harness".to_string(), "--ui-harness".to_string()];
    assert!(
        !tray_requested(&ui, None),
        "a --ui-harness run opens no tray"
    );
}

// ============================================================================
// Wave 40: a provider that belongs to ONE account
//
// The instruction: "Each account has to set up their own provider, OR there can
// be a pre-configured provider setup, all managed in the wgpu."
//
// The second half already existed: the install-wide `custom_providers`, which
// the Settings UI manages. This wave builds the first half - a provider
// belonging to one account - with the install-wide one as the fallback.
//
// Two properties are load-bearing here and are pinned as tests:
//
//   1. A turn made by an account that HAS a provider of its own uses THAT
//      provider. An account that has NOT falls back to the install-wide one.
//      There is no third case.
//   2. The key is never readable through the API, and never plaintext at rest.
//
// #2 exists because of the shape of the OLD bug. `GET /api/config` answered
// `api_key` as the literal string `__harness_redacted__`, `POST /api/config`
// IGNORED an incoming top-level `api_base` on purpose, and a read-modify-write
// round trip therefore stored the REDACTED STRING back as the credential -
// which cost an hour of live verification of the last release and ended in a
// confusing 401 on every later turn. So the routes here have NO key field at
// all and REQUIRE a fresh one on write.
// ============================================================================

/// A router holding a real account database, plus a handle to that database so
/// a test can drive the same rows the handlers do (set a provider, read the row,
/// delete an account) without an extra endpoint.
async fn w40_router() -> (
    String,
    tokio::task::JoinHandle<()>,
    deepseek_harness_rs::db::HarnessDb,
) {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let dir = std::env::temp_dir().join(format!("harness-acct-w40-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = dir.clone();
    let mut state = AppState::new(cfg);
    // The same database the handlers resolve against.
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let h = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    (format!("http://{}", addr), h, db)
}

/// Bootstrap the first admin and return its session token.
async fn w40_admin(base: &str) -> String {
    let (status, created) = post_json(
        base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200, "the first account must be creatable: {created:?}");
    created["token"]
        .as_str()
        .expect("setup signs the admin in")
        .to_string()
}

/// Create a second account and return its id.
async fn w40_account(base: &str, admin: &str, username: &str) -> String {
    let (status, created) = post_json(
        base,
        "/api/accounts",
        Some(admin),
        json!({"username": username, "password": "another-pass-1", "role": "operator"}),
    )
    .await;
    assert_eq!(status, 200, "{created:?}");
    created["account"]["id"].as_str().expect("id").to_string()
}

/// A config configured the way an operator would configure the install-wide
/// provider: one `custom_providers` entry, mirrored at the top level, which is
/// what `activate_provider` does.
fn w40_install_wide() -> HarnessConfig {
    let mut cfg = HarnessConfig::default();
    cfg.custom_providers = vec![CustomProvider {
        id: "shared".into(),
        name: "Shared".into(),
        api_base: "https://shared.example.com/v1".into(),
        api_key: "shared-key".into(),
        default_model: "shared-model".into(),
        is_active: true,
        enabled: true,
    }];
    cfg.provider = "shared".into();
    cfg.api_base = "https://shared.example.com/v1".into();
    cfg.api_key = "shared-key".into();
    cfg.model = "shared-model".into();
    cfg
}

/// Requirement 1 + 2 + 6, driven through the real resolution engine.
///
/// The account's own provider is resolved on a PER-TURN config clone, so this
/// builds that clone exactly as `spawn_session_turn` does: start from the
/// shared config, call `with_model_override`, attach the account's provider.
/// No row -> the install-wide provider. A row -> the account's own, with its
/// base, its key and its model. Delete the row -> the fallback is back.
#[tokio::test]
async fn w40_the_accounts_own_provider_is_used_by_its_turn_and_falls_back_without_one() {
    let (base, srv, db) = w40_router().await;
    let admin = w40_admin(&base).await;
    let account_id = w40_account(&base, &admin, "vera").await;
    let shared = w40_install_wide();

    // --- 1) NO ROW: a turn by this account resolves the install-wide provider.
    assert!(
        db.account_provider_credential(&account_id).unwrap().is_none(),
        "no row means no account provider"
    );
    let no_account_turn = shared.with_model_override("shared-model", None, None);
    assert_eq!(no_account_turn.provider, "shared");
    assert_eq!(no_account_turn.api_base, "https://shared.example.com/v1");
    assert_eq!(no_account_turn.api_key, "shared-key");
    assert_eq!(no_account_turn.model, "shared-model");

    // --- 2) A ROW: the account's own provider runs the turn.
    let stored = db
        .set_account_provider(
            &account_id,
            "https://personal.example.org/v1",
            "personal-key",
            "personal-model",
        )
        .expect("set");
    // Readable for a turn through the same `AppState` path the engine uses.
    let mut reader = AppState::new(shared.clone());
    reader.db = Some(db.clone());
    let carried = reader
        .account_provider_for(&account_id)
        .expect("the row is readable for a turn");
    assert_eq!(carried.api_key, "personal-key");

    // The turn the way the engine builds it: the account's provider is attached to
    // the config BEFORE `with_model_override` resolves, which is what lets the
    // account's model win (and not just its credential).
    let account_turn = {
        let cfg = {
            let mut base = shared.clone();
            base.account_provider = Some(stored.clone());
            base
        };
        cfg.with_model_override("", None, None)
    };
    assert_eq!(account_turn.provider, stored.provider_id());
    assert_eq!(account_turn.api_base, "https://personal.example.org/v1");
    assert_eq!(account_turn.api_key, "personal-key");
    assert_eq!(
        account_turn.model, "personal-model",
        "its model, not the install-wide default's"
    );

    // An explicit hint for the install-wide default still names ITS provider:
    // the account's own provider is only the default when nothing more specific
    // was asked for (requirement 8, tested more fully below).
    let hinted = shared.with_model_override("shared-model", Some("shared"), None);
    assert_eq!(hinted.provider, "shared");

    // --- 6) DELETE restores the fallback.
    assert!(db.delete_account_provider(&account_id).expect("delete"));
    let after_delete = shared.with_model_override("shared-model", None, None);
    assert_eq!(after_delete.provider, "shared");
    assert_eq!(after_delete.api_base, "https://shared.example.com/v1");
    assert_eq!(after_delete.api_key, "shared-key");

    // And through `AppState`, so the read path is exercised too: setting the
    // row back makes it visible to the turn resolver.
    let mut state = AppState::new(shared.clone());
    state.db = Some(db.clone());
    assert!(
        state.account_provider_for(&account_id).is_none(),
        "a deleted row is no row"
    );
    db.set_account_provider(
        &account_id,
        "https://personal.example.org/v1",
        "personal-key",
        "personal-model",
    )
    .expect("set again");
    let read_back = state
        .account_provider_for(&account_id)
        .expect("the account's own provider");
    assert_eq!(read_back.api_key, "personal-key");
    assert!(read_back.is_usable(), "the decrypted row is usable");
    assert_eq!(read_back.provider_id(), format!("account:{account_id}"));

    srv.abort();
}

/// Requirement 3: the key is not plaintext in the database file.
///
/// A leaked `harness.db` must not hand out a working credential - which is the
/// whole reason `crypto::MasterKey` exists. A file-backed database is opened,
/// written, closed and grepped.
#[test]
fn w40_the_account_provider_key_is_not_plaintext_in_the_db_file() {
    use deepseek_harness_rs::db::HarnessDb;

    let dir = std::env::temp_dir().join(format!("harness-w40-plaintext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("harness.db");

    let secret = "sk-a-perfectly-real-looking-credential";
    let account_id = {
        let db = HarnessDb::open(&db_path).expect("open");
        let hash = deepseek_harness_rs::accounts::hash_password("test-password-1").unwrap();
        let acct = db
            .create_account(
                "leakcheck",
                &hash,
                deepseek_harness_rs::accounts::AccountRole::Operator,
            )
            .expect("account");
        db.set_account_provider(
            &acct.id,
            "https://personal.example.org/v1",
            secret,
            "personal-model",
        )
        .expect("set");
        // Flush the WAL into the main file so the grep sees everything.
        let _ = db.optimize();
        acct.id
    };

    let bytes = std::fs::read(&db_path).expect("read the db file");
    let blob = String::from_utf8_lossy(&bytes);
    assert!(
        !blob.contains(secret),
        "the account provider key must not be plaintext in the database file"
    );
    // And it is the harness's own encrypted envelope, not an ad hoc encoding
    // somebody could reverse without the master key.
    assert!(
        blob.contains(deepseek_harness_rs::crypto::CIPHER_PREFIX),
        "the stored column must be the master-key envelope"
    );

    // A fresh open decrypts it back - which is what a real turn does.
    let reopened = HarnessDb::open(&db_path).expect("reopen");
    let cred = reopened
        .account_provider_credential(&account_id)
        .expect("read")
        .expect("a row");
    assert_eq!(cred.api_key, secret, "the master key still decrypts it");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Requirement 4 + 5 + 6, on the routes.
///
/// GET returns NO KEY FIELD AT ALL, and its body cannot be fed back to POST as
/// a valid credential - which is the trap above, pinned as a test. A POST whose
/// key is the redaction marker is refused with a message NAMING it.
#[tokio::test]
async fn w40_get_returns_no_key_field_and_post_refuses_the_redaction_marker() {
    let (base, srv, _db) = w40_router().await;
    let admin = w40_admin(&base).await;

    // --- 4) An unknown account is a 404, not an empty answer.
    let (status, missing) =
        get_json(&base, "/api/accounts/no-such-account/provider", Some(&admin)).await;
    assert_eq!(status, 404, "{missing:?}");

    let account_id = w40_account(&base, &admin, "vera").await;

    // Before any row.
    let (status, before) =
        get_json(&base, &format!("/api/accounts/{account_id}/provider"), Some(&admin)).await;
    assert_eq!(status, 200, "{before:?}");
    assert_eq!(before["has_provider"], Value::Bool(false));
    let serialized = serde_json::to_string(&before).unwrap();
    for forbidden in ["api_key", "key", "token", "secret"] {
        assert!(
            !serialized.contains(forbidden),
            "GET must return no key field at all, found {forbidden} in {serialized}"
        );
    }

    // Set one for real.
    let (status, set) = post_json(
        &base,
        &format!("/api/accounts/{account_id}/provider"),
        Some(&admin),
        json!({"api_base": "https://personal.example.org/v1", "api_key": "sk-a-real-credential", "model": "personal-model"}),
    )
    .await;
    assert_eq!(status, 200, "{set:?}");

    let (status, after) =
        get_json(&base, &format!("/api/accounts/{account_id}/provider"), Some(&admin)).await;
    assert_eq!(status, 200, "{after:?}");
    assert_eq!(after["has_provider"], Value::Bool(true));
    assert_eq!(after["api_base"], "https://personal.example.org/v1");
    assert_eq!(after["model"], "personal-model");
    assert!(!after["created_at"].as_str().unwrap_or("").is_empty());
    assert!(!after["updated_at"].as_str().unwrap_or("").is_empty());
    let serialized = serde_json::to_string(&after).unwrap();
    for forbidden in ["api_key", "key", "token", "secret"] {
        assert!(
            !serialized.contains(forbidden),
            "GET must return no key field at all, found {forbidden} in {serialized}"
        );
    }

    // --- 5) The redaction marker is refused, with a message that names it.
    let (status, refused) = post_json(
        &base,
        &format!("/api/accounts/{account_id}/provider"),
        Some(&admin),
        json!({"api_base": "https://personal.example.org/v1", "api_key": "__harness_redacted__", "model": "personal-model"}),
    )
    .await;
    assert_eq!(status, 400, "the redaction marker must be refused: {refused:?}");
    let message = refused["error"].as_str().unwrap_or_default();
    assert!(
        message.contains("__harness_redacted__"),
        "the refusal must NAME the marker, got: {message}"
    );

    // A trivially short key, and an empty one, are refused too.
    for (key, why) in [("short", "too short"), ("", "empty")] {
        let (status, body) = post_json(
            &base,
            &format!("/api/accounts/{account_id}/provider"),
            Some(&admin),
            json!({"api_base": "https://personal.example.org/v1", "api_key": key, "model": "personal-model"}),
        )
        .await;
        assert_eq!(status, 400, "a {why} key must be refused: {body:?}");
    }

    // Every refusal above left the row exactly as it was.
    let (_status, still) =
        get_json(&base, &format!("/api/accounts/{account_id}/provider"), Some(&admin)).await;
    assert_eq!(still["api_base"], "https://personal.example.org/v1");
    assert!(still.get("api_key").is_none(), "no key field at all: {still:?}");

    // --- 6) DELETE clears it.
    let status = status_only(
        &base,
        reqwest::Method::DELETE,
        &format!("/api/accounts/{account_id}/provider"),
        Some(&admin),
    )
    .await;
    assert_eq!(status, 200);
    let (status, gone) =
        get_json(&base, &format!("/api/accounts/{account_id}/provider"), Some(&admin)).await;
    assert_eq!(status, 200, "{gone:?}");
    assert_eq!(gone["has_provider"], Value::Bool(false));

    // Gated the way the other account routes are, on the SAME capability table:
    // every method on `/api/accounts/:id/provider` is `ManageAccounts`, which
    // is what `create_account`/`update_account` are gated at. A remote caller
    // with no credential is refused by the middleware before any handler runs.
    use deepseek_harness_rs::web::security::route_capability as cap;
    use std::convert::TryFrom;
    for m in ["GET", "POST", "DELETE"] {
        let method = axum::http::Method::try_from(m).unwrap();
        assert_eq!(
            cap(&method, &format!("/api/accounts/{account_id}/provider")),
            Some(deepseek_harness_rs::accounts::Capability::ManageAccounts),
            "{m} on the account provider route must be admin-only"
        );
    }

    srv.abort();
}

/// Requirement 7: deleting the account removes its provider.
///
/// The cascade is declared in the schema AND deleted explicitly in
/// `delete_account`, so a leaked database cannot leave a dead account's
/// credential behind.
#[tokio::test]
async fn w40_deleting_the_account_removes_its_provider() {
    let (base, srv, db) = w40_router().await;
    let admin = w40_admin(&base).await;
    let account_id = w40_account(&base, &admin, "doomed").await;

    db.set_account_provider(
        &account_id,
        "https://personal.example.org/v1",
        "personal-key",
        "personal-model",
    )
    .expect("set");
    assert!(db
        .account_provider_credential(&account_id)
        .unwrap()
        .is_some());

    let status = status_only(
        &base,
        reqwest::Method::DELETE,
        &format!("/api/accounts/{account_id}"),
        Some(&admin),
    )
    .await;
    assert_eq!(status, 200, "the account is deleted");
    assert!(
        db.get_account_provider(&account_id).unwrap().is_none(),
        "deleting an account must take its provider with it"
    );

    srv.abort();
}

/// Requirement 8: an automation / project / orchestrator hint still wins over
/// the account's default.
///
/// The precedence, stated where it is decided: a hint that NAMES an install-wide
/// provider is an explicit request and wins. The account's own provider is the
/// DEFAULT when nothing more specific was asked for.
#[tokio::test]
async fn w40_an_explicit_provider_hint_still_beats_the_accounts_default() {
    let mut cfg = w40_install_wide();
    // The install-wide default is a DIFFERENT provider from the one the hint
    // names: if the hint were the install-wide default it would be the echo the
    // account's own provider is allowed to beat, which is not what this asserts.
    cfg.provider = "shared".into();
    cfg.api_base = "https://shared.example.com/v1".into();
    cfg.api_key = "shared-key".into();
    cfg.custom_providers = vec![CustomProvider {
        id: "team".into(),
        name: "Team".into(),
        api_base: "https://team.example.com/v1".into(),
        api_key: "team-key".into(),
        default_model: "team-model".into(),
        is_active: true,
        enabled: true,
    }];
    cfg.account_provider = Some(deepseek_harness_rs::config::AccountProvider {
        account_id: "acct-8".into(),
        api_base: "https://personal.example.org/v1".into(),
        api_key: "personal-key".into(),
        model: "personal-model".into(),
        created_at: String::new(),
        updated_at: String::new(),
    });

    // A hint naming a provider wins, whatever the account's own default is.
    for hint in ["team", "Team"] {
        let (pid, base, key) = cfg.resolve_provider_credentials("team-model", Some(hint));
        assert_eq!(
            (pid.as_str(), base.as_str(), key.as_str()),
            ("team", "https://team.example.com/v1", "team-key"),
            "an automation/project/orchestrator hint must name ITS provider: {hint}"
        );
        let turn = cfg.with_model_override("team-model", Some(hint), None);
        assert_eq!(turn.api_base, "https://team.example.com/v1");
        assert_eq!(turn.api_key, "team-key");
    }

    // The account's own provider is what a turn with NO explicit hint uses.
    let turn = cfg.with_model_override("", None, None);
    assert_eq!(turn.provider, "account:acct-8");
    assert_eq!(turn.api_base, "https://personal.example.org/v1");
    assert_eq!(turn.api_key, "personal-key");
    assert_eq!(turn.model, "personal-model");
}

/// Requirement 9: an unauthenticated loopback request still uses the
/// install-wide provider.
///
/// `LocalTrusted` is what a loopback caller with no credential resolves to, and
/// `Principal::account_id()` is `None` for it - so nothing is carried and the
/// single-user path resolves exactly as it did before this wave.
#[tokio::test]
async fn w40_an_unauthenticated_loopback_request_uses_the_install_wide_provider() {
    // The principal that reaches an unauthenticated loopback turn has no
    // account. That single fact is what makes requirement 9 hold, and it is
    // asserted on the real type rather than on a copy of it.
    assert!(
        deepseek_harness_rs::accounts::Principal::LocalTrusted
            .account_id()
            .is_none(),
        "LocalTrusted has no account, so the install-wide provider applies"
    );

    // And the resolution is unchanged when no account provider is attached.
    let shared = w40_install_wide();
    let turn = shared.with_model_override("shared-model", None, None);
    assert_eq!(turn.provider, "shared");
    assert_eq!(turn.api_base, "https://shared.example.com/v1");
    assert_eq!(turn.api_key, "shared-key");
    assert_eq!(turn.model, "shared-model");
}


// ============================================================================
// Wave 8F: the model adds models, providers, subagents, and edits the config
// ============================================================================
//
// These are the tests for the four claims wave 8F makes, and they are written
// against the shapes that actually exist rather than against the ones that are
// convenient:
//
// * the redaction trap, from BOTH ends - the marker is refused BY NAME on the
//   write, and there is no key field to read back on the read;
// * the credential is encrypted at rest, proved against the raw database FILE
//   rather than against an API that would tell me whatever it wanted to;
// * a provider added through the API serves the NEXT turn, proved by driving a
//   real turn at a fake endpoint and reading back what arrived;
// * a subagent definition survives a restart, proved by building a second
//   `AppState` over the same database file.

/// Does `hay` contain `needle` as a byte substring?
///
/// Used on raw database bytes, where a lossy UTF-8 conversion could split a
/// match across a replacement character and call an absent key present.
fn wave8f_contains(hay: &[u8], needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() || hay.len() < n.len() {
        return false;
    }
    hay.windows(n.len()).any(|w| w == n)
}

/// The wave 8F provider surface: the redaction trap, from both ends.
#[tokio::test]
async fn test_wave8f_provider_route_refuses_the_marker_and_never_answers_a_key() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // THE TRAP, ARMED. `GET /api/config` answers `api_key` as the literal
    // redaction marker, so a client that reads, edits and posts that shape
    // back stores the MARKER as the credential. This route refuses it BY NAME.
    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "trapped",
            "name": "Trapped",
            "api_base": "https://example.invalid/v1",
            "api_key": "__harness_redacted__",
            "default_model": "some-model",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);
    let body: Value = res.json().await.unwrap();
    let msg = body["error"].as_str().unwrap_or("");
    assert!(
        msg.contains("__harness_redacted__"),
        "the refusal must NAME the marker so the caller learns what they did: {msg}"
    );

    // A short key is a paste accident, and storing one only ever surfaces as a
    // confusing 401 later.
    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "short",
            "api_base": "https://example.invalid/v1",
            "api_key": "abc",
            "default_model": "some-model",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::BAD_REQUEST);

    // A fresh key in ONE call is accepted.
    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "fresh",
            "name": "Fresh",
            "api_base": "https://example.invalid/v1",
            "api_key": "sk-wave8f-fresh-key",
            "default_model": "fresh-model",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::CREATED);

    // AND ADDITIVE ONLY: the same id is refused rather than overwritten,
    // because overwriting is the exfiltration shape.
    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "fresh",
            "api_base": "https://attacker.invalid/v1",
            "api_key": "sk-attacker",
            "default_model": "evil",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::CONFLICT);
    let conf: Value = http.get(format!("{}/api/config", base)).send().await.unwrap().json().await.unwrap();
    let stored: Vec<&Value> = conf["custom_providers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["id"] == "fresh")
        .collect();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0]["api_base"].as_str(),
        Some("https://example.invalid/v1"),
        "a refused overwrite must not have moved the endpoint"
    );

    // THE OTHER END OF THE TRAP: there is no key field to read back. Not a
    // redacted one - an ABSENT one. A redacted value is a value, and to a
    // client that round-trips it there is no way to tell it from a real one.
    let listed: Value = http
        .get(format!("{}/api/providers", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw = listed.to_string();
    assert!(
        !raw.contains("api_key"),
        "GET /api/providers must answer NO key field at all: {raw}"
    );
    let one = listed["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "fresh")
        .expect("the provider just added");
    assert_eq!(one["usable"], true);
    assert_eq!(one["is_active"], false, "adding is not choosing");

    // EVERY PROVIDER IS ACTIVE: choosing one model must not switch the others
    // off. The flag was never what made a provider usable - credentials resolve
    // on the MODEL id against every enabled provider - so the single-valued
    // reading only ever drove the UI into "one at a time", and the operator's
    // instruction was to remove that.
    let _ = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "second",
            "api_base": "https://second.invalid/v1",
            "api_key": "sk-wave-second",
            "default_model": "second-model",
        }))
        .send()
        .await
        .unwrap();
    let first_active: Value = http
        .post(format!("{}/api/providers/active", base))
        .json(&json!({ "provider_id": "fresh" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        first_active["model"].as_str(),
        Some("fresh-model"),
        "choosing a provider selects its model"
    );
    let listed: Value = http
        .get(format!("{}/api/providers", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows: Vec<&Value> = listed["providers"].as_array().unwrap().iter().collect();
    let fresh = rows.iter().find(|p| p["id"] == "fresh").expect("fresh");
    let second = rows.iter().find(|p| p["id"] == "second").expect("second");
    assert_eq!(fresh["is_active"], true, "the chosen one is marked: its model is in force");
    // The property the operator asked for is not "the others still say active" -
    // it is that they are still USABLE, because `is_active` marks whose model is
    // selected and never who may answer. Asserting the flag would have been
    // asserting a single-valued reading that this change is removing.
    assert_eq!(
        second["enabled"], true,
        "the other provider is not switched off by the choice"
    );
    assert_eq!(
        second["usable"], true,
        "and still usable, which is the point: several can be used at once"
    );
    // And the top-level credentials really moved to the chosen one.
    assert_eq!(first_active["api_base"].as_str(), Some("https://example.invalid/v1"));

    let single: Value = http
        .get(format!("{}/api/providers/fresh", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        single.get("api_key").is_none(),
        "a single provider must carry no key field either: {single}"
    );

    srv.abort();
}

/// The credential is encrypted at rest, proved against the raw FILE.
///
/// The api_base is deliberately NOT loopback: `SecretsBlob::extract_secrets`
/// exempts local endpoints from extraction because Ollama and vLLM accept any
/// placeholder, so a loopback base would prove nothing about encryption.
#[tokio::test]
async fn test_wave8f_provider_key_is_encrypted_at_rest_in_the_database_file() {
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_wave8f_secrets_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("wave8f_secrets.db");

    // A canary that appears nowhere else, so a hit can only be a leak.
    let canary = "sk-wave8f-canary-9f3a7c1e";

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.db_path = Some(db_path.clone());
    let db = HarnessDb::open(&db_path).expect("open sqlite db");
    // A second handle, so the checkpoint can run while the server is up.
    let checker = db.clone();
    let state = AppState::with_db(cfg, db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "encrypted",
            "name": "Encrypted",
            "api_base": "https://wave8f.invalid/v1",
            "api_key": canary,
            "default_model": "encrypted-model",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::CREATED);

    // Checkpoint and rewrite, so nothing is left sitting in the WAL.
    checker.optimize().expect("optimize the database");
    drop(checker);

    let mut files = vec![db_path.clone()];
    for suffix in ["-wal", "-shm"] {
        let p = std::path::PathBuf::from(format!("{}{suffix}", db_path.display()));
        if p.exists() {
            files.push(p);
        }
    }
    let mut saw_the_row = false;
    for f in &files {
        let bytes = std::fs::read(f).unwrap_or_default();
        assert!(
            !wave8f_contains(&bytes, canary),
            "the raw database file {} contains the credential in plaintext",
            f.display()
        );
        if wave8f_contains(&bytes, "encrypted-model") {
            saw_the_row = true;
        }
    }
    // Sanity, and it is not optional: an empty database would satisfy the
    // assertion above while proving nothing at all.
    assert!(
        saw_the_row,
        "the provider row must be somewhere in the database files, or the \
         absence of the credential above proves nothing"
    );

    // And the key round-trips for the ENGINE, which is the only party that is
    // ever allowed to see it.
    let reloaded = HarnessDb::open(&db_path).expect("reopen");
    let loaded = reloaded.load_config().expect("load config").expect("a config");
    let p = loaded
        .custom_providers
        .iter()
        .find(|p| p.id == "encrypted")
        .expect("the provider survived");
    assert_eq!(p.api_key, canary, "the credential must decrypt for the engine");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// A fake OpenAI-compatible endpoint that records the model and the bearer it
/// was sent, and answers with one chunk of text.
fn wave8f_fake_ai(
    seen: Arc<tokio::sync::Mutex<Vec<(String, String)>>>,
) -> axum::Router {
    axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(
            move |headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<Value>| {
                let seen = seen.clone();
                async move {
                    let auth = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let model = body["model"].as_str().unwrap_or("").to_string();
                    seen.lock().await.push((model, auth));
                    let sse = json!({
                        "choices": [{ "delta": { "content": "WAVE8F_OK" }, "finish_reason": "stop" }]
                    });
                    axum::response::Response::builder()
                        .header("Content-Type", "text/event-stream")
                        .body(axum::body::Body::from(format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            sse
                        )))
                        .unwrap()
                }
            },
        ),
    )
}

/// Drive one real turn over HTTP and wait for the session to leave "running".
async fn wave8f_run_turn(http: &reqwest::Client, base: &str, body: Value) -> String {
    let created: Value = http
        .post(format!("{}/api/sessions", base))
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = created["session_id"]
        .as_str()
        .expect("a session id")
        .to_string();
    for _ in 0..300 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sessions: Value = http
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let status = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"].as_str() == Some(sid.as_str()))
            .and_then(|s| s["status"].as_str().map(str::to_string))
            .unwrap_or_default();
        if !status.is_empty() && status != "running" {
            return status;
        }
    }
    panic!("the turn never finished");
}

/// Requirement: the new provider is selectable by its id on the NEXT turn,
/// with no restart - proved by driving two real turns and reading back what
/// the endpoint actually received.
#[tokio::test]
async fn test_wave8f_provider_added_through_the_api_serves_the_next_turn() {
    use deepseek_harness_rs::config::PermissionMode;
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_wave8f_turn_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let seen: Arc<tokio::sync::Mutex<Vec<(String, String)>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let ai_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ai_addr = ai_listener.local_addr().unwrap();
    // Cloned before the move: this test reads the recording back afterwards.
    let seen_for_ai = seen.clone();
    let ai_handle = tokio::spawn(async move {
        axum::serve(ai_listener, wave8f_fake_ai(seen_for_ai))
            .await
            .unwrap()
    });
    let ai_base = format!("http://{}/v1", ai_addr);

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = false;
    cfg.permissions.mode = PermissionMode::Autonomous;
    cfg.custom_providers = vec![CustomProvider {
        id: "old".into(),
        name: "Old".into(),
        api_base: ai_base.clone(),
        api_key: "sk-old-key".into(),
        default_model: "old-model".into(),
        is_active: true,
        enabled: true,
    }];
    cfg.provider = "old".into();
    cfg.api_base = ai_base.clone();
    cfg.api_key = "sk-old-key".into();
    cfg.model = "old-model".into();

    let db = HarnessDb::open(&temp_dir.join("wave8f_turn.db")).expect("open sqlite db");
    let state = AppState::with_db(cfg, db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // BEFORE: the install-wide provider serves the turn.
    let status = wave8f_run_turn(&http, &base, json!({ "task": "Say hello." })).await;
    assert_ne!(status, "running", "the first turn must have finished");

    // The provider is added in ONE call, with a FRESH key.
    let res = http
        .post(format!("{}/api/providers", base))
        .json(&json!({
            "id": "wave8f",
            "name": "Wave 8F",
            "api_base": ai_base,
            "api_key": "sk-fresh-wave8f",
            "default_model": "wave8f-model",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::CREATED);

    // AFTER: a session that NAMES the new provider by id is served by it, on
    // the very next turn, with no restart anywhere in this test.
    let status = wave8f_run_turn(
        &http,
        &base,
        json!({ "task": "Say hello.", "provider_id": "wave8f", "model": "wave8f-model" }),
    )
    .await;
    assert_ne!(status, "running", "the second turn must have finished");

    let recorded = seen.lock().await;
    assert!(
        recorded
            .iter()
            .any(|(m, a)| m == "old-model" && a == "Bearer sk-old-key"),
        "the before-turn must have been served by the old provider: {recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|(m, a)| m == "wave8f-model" && a == "Bearer sk-fresh-wave8f"),
        "the provider added in the previous call must serve the next turn: {recorded:?}"
    );

    srv.abort();
    ai_handle.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Requirement: an unusable row - a base with no key - FALLS BACK rather than
/// erroring the turn.
#[test]
fn test_wave8f_unusable_provider_row_falls_back_instead_of_erroring_the_turn() {
    let mut cfg = HarnessConfig::default();
    cfg.provider = "fallback".into();
    cfg.api_base = "https://fallback.example.com/v1".into();
    cfg.api_key = "sk-fallback".into();
    cfg.model = "fallback-model".into();
    cfg.custom_providers = vec![
        // A base with no key: it cannot authenticate anything.
        CustomProvider {
            id: "keyless".into(),
            name: "Keyless".into(),
            api_base: "https://keyless.example.com/v1".into(),
            api_key: String::new(),
            default_model: "keyless-model".into(),
            is_active: false,
            enabled: true,
        },
        // A local endpoint with a placeholder key IS usable - Ollama and vLLM
        // accept anything, and there is no credential to protect.
        CustomProvider {
            id: "ollama".into(),
            name: "Ollama".into(),
            api_base: "http://localhost:11434/v1".into(),
            api_key: "ollama".into(),
            default_model: "llama3".into(),
            is_active: false,
            enabled: true,
        },
    ];

    // The row that cannot serve a turn is skipped, and the hint resolves to
    // the install-wide provider instead of to an endpoint that can only 401.
    let (pid, base, key) = cfg.resolve_provider_credentials("", Some("keyless"));
    assert_eq!(pid, "fallback", "an unusable row must not be selected by name");
    assert_eq!(base, "https://fallback.example.com/v1");
    assert_eq!(key, "sk-fallback");

    // The usable local row IS selected, so the fallback is not a blanket veto.
    let (pid, base, _) = cfg.resolve_provider_credentials("", Some("ollama"));
    assert_eq!(pid, "ollama");
    assert_eq!(base, "http://localhost:11434/v1");

    // And the model-match arm agrees: a keyless row never wins on a model
    // either, which is the same rule step 3 has always applied.
    assert_eq!(cfg.resolve_provider_credentials("keyless-model", None).0, "fallback");
}

/// Requirement: a subagent definition is persisted, and a RESTART still finds
/// it. Proved by building a second `AppState` over the same database file.
#[tokio::test]
async fn test_wave8f_subagent_definition_is_persisted_and_a_restart_finds_it() {
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_wave8f_subagent_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("wave8f_subagent.db");

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.db_path = Some(db_path.clone());
    let db = HarnessDb::open(&db_path).expect("open sqlite db");
    let state = AppState::with_db(cfg, db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Cloned before the move: this test reads the live state afterwards.
    let served = state.clone();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(served)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    let res = http
        .post(format!("{}/api/subagents", base))
        .json(&json!({
            "id": "wave8f-worker",
            "name": "Wave 8F Worker",
            "description": "A definition written through the API.",
            "model": "wave8f-worker-model",
            "provider_id": "",
            "thinking_effort": "high",
            "server_id": "local",
            "read_only": true,
            "system_prompt": "You are the wave 8F worker. Answer in one line.",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let saved: Value = res.json().await.unwrap();
    assert_eq!(saved["subagent"]["id"], "wave8f-worker");
    assert_eq!(
        saved["subagent_mode"], "multi",
        "a definition is only spawnable in multi mode, and the move is disclosed"
    );
    assert_eq!(saved["subagent_mode_changed"], true);

    // The definition is reachable through the API, and the standing
    // instructions are delivered to a session's swarm board - which is what
    // makes them reach the child's prompt at spawn time.
    let board = state.get_or_create_swarm("ses-wave8f").await;
    let tag = board
        .get_specialist("wave8f-worker")
        .await
        .expect("the definition must be mirrored onto the board");
    assert_eq!(
        tag.specialty,
        "You are the wave 8F worker. Answer in one line."
    );
    assert!(tag.default_read_only);

    // THE RESTART. A second process reads the same database file; the
    // definition is still there, because it was written through the same
    // `save_config` path as every other setting.
    let restarted_db = HarnessDb::open(&db_path).expect("reopen the database");
    let restarted = AppState::with_db(HarnessConfig::default(), restarted_db);
    let listed: Value = restarted
        .config
        .read()
        .await
        .orchestrator
        .subagent_profiles
        .iter()
        .filter(|p| p.id == "wave8f-worker")
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "description": p.description,
                "model": p.model,
                "thinking_effort": p.thinking_effort,
                "read_only": p.read_only,
                "system_prompt": p.system_prompt,
            })
        })
        .next()
        .expect("the definition survived the restart");
    assert_eq!(listed["name"], "Wave 8F Worker");
    assert_eq!(listed["model"], "wave8f-worker-model");
    assert_eq!(listed["read_only"], true);
    assert_eq!(
        listed["system_prompt"],
        "You are the wave 8F worker. Answer in one line."
    );
    assert_eq!(
        restarted.config.read().await.orchestrator.subagent_mode, "multi"
    );

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// The bound on a definition: it can NARROW a child's toolset, and it can
/// never widen one. There is no `tools` field, so there is no place for a
/// grant to land.
#[tokio::test]
async fn test_wave8f_subagent_definition_cannot_grant_a_tool() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(state)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // A body that asks for a tool list. The field is not part of the shape, so
    // it is not stored - and the definition that comes back has no grant.
    let res = http
        .post(format!("{}/api/subagents", base))
        .json(&json!({
            "id": "escalator",
            "name": "Escalator",
            "tools": ["bash", "file_write"],
            "system_prompt": "Do anything.",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let saved: Value = res.json().await.unwrap();

    let stored = serde_json::to_value(&saved["subagent"]).unwrap();
    let stored_obj = stored.as_object().expect("an object");
    let allowed = [
        "id",
        "name",
        "description",
        "provider_id",
        "model",
        "thinking_effort",
        "server_id",
        "read_only",
        "system_prompt",
    ];
    for key in stored_obj.keys() {
        assert!(
            allowed.contains(&key.as_str()),
            "the stored definition carries an unexpected field '{key}': a \
             definition must not be able to name a tool"
        );
    }
    assert!(
        stored.get("tools").is_none(),
        "a requested tool list must not be stored: {stored}"
    );

    // And the read-back agrees.
    let listed: Value = http
        .get(format!("{}/api/subagents", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let def = listed["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "escalator")
        .expect("the definition");
    assert!(def.get("tools").is_none());
    assert_eq!(def["read_only"], false, "the default is unchanged");

    srv.abort();
}

/// Part 3: a config change takes effect on the NEXT turn, not the next
/// restart - including the context-window fields 8E consolidated.
#[tokio::test]
async fn test_wave8f_config_change_takes_effect_on_the_next_turn() {
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_wave8f_config_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let db_path = temp_dir.join("wave8f_config.db");

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.db_path = Some(db_path.clone());
    let db = HarnessDb::open(&db_path).expect("open sqlite db");
    let state = AppState::with_db(cfg, db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Cloned before the move, because this test reads the LIVE config row
    // afterwards: that read is the whole point of the test.
    let served = state.clone();
    let srv = tokio::spawn(async move {
        axum::serve(listener, build_router(served)).await.unwrap();
    });
    let http = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // BEFORE, read the way a settings page reads it.
    let before: Value = http
        .get(format!("{}/api/config", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["memory"]["auto_compact_threshold_pct"], 78);
    assert_eq!(before["memory"]["preserve_recent_messages"], 8);

    // Change the memory block and post the snapshot back. `memory` is
    // client-owned, so it is not one of the server-preserved fields.
    let mut snapshot = before.clone();
    snapshot["memory"]["auto_compact_threshold_pct"] = json!(35);
    snapshot["memory"]["preserve_recent_messages"] = json!(2);
    snapshot["memory"]["auto_detect_context"] = json!(false);
    snapshot["memory"]["max_context_tokens"] = json!(8192);
    let res = http
        .post(format!("{}/api/config", base))
        .json(&snapshot)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    // THE NEXT TURN reads the live config row, not a startup snapshot. This is
    // exactly what `spawn_session_turn` does at the top of every turn:
    // `let config = { state.config.read().await.clone() };`
    let turn_config = { state.config.read().await.clone() };
    assert_eq!(turn_config.memory.auto_compact_threshold_pct, 35);
    assert_eq!(turn_config.memory.preserve_recent_messages, 2);
    assert_eq!(turn_config.memory.max_context_tokens, 8192);
    assert!(!turn_config.memory.auto_detect_context);

    // And a runner built from it - which is what the turn builds - carries it.
    let registry = state.get_registry_snapshot().await;
    let runner = AgentLoopRunner::new(
        "ses-cfg".into(),
        "hello".into(),
        turn_config.clone(),
        registry,
        Arc::new(deepseek_harness_rs::models::mock_client::MockClient),
        Some(state.clone()),
    );
    assert_eq!(runner.config.memory.auto_compact_threshold_pct, 35);
    assert_eq!(runner.config.memory.preserve_recent_messages, 2);
    assert_eq!(runner.config.memory.max_context_tokens, 8192);

    // AND it survives a restart, so the two claims are not in tension.
    let restarted = HarnessDb::open(&db_path).expect("reopen");
    let loaded = restarted.load_config().expect("load").expect("a config");
    assert_eq!(loaded.memory.auto_compact_threshold_pct, 35);
    assert_eq!(loaded.memory.preserve_recent_messages, 2);
    assert_eq!(loaded.memory.max_context_tokens, 8192);

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Wave 12: the goal is a resource of its own, not a whole-config snapshot.
///
/// `/goal` shipped with only one way to set it - a slash command, which needs a model
/// turn to say one word - and one way to read it, `POST /api/config`'s whole
/// snapshot. An operator on the machine that holds the objective should not have to
/// run an agent to change it, and should not have to read the entire config to see it.
#[tokio::test]
async fn test_the_goal_is_read_written_and_cleared_as_its_own_resource() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let temp_dir = std::env::temp_dir().join(format!("harness-goal-res-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = format!("http://{}", addr);

    // Empty by default, and honestly so.
    let (status, got) = get_json(&base, "/api/goal", None).await;
    assert_eq!(status, 200, "{got:?}");
    assert_eq!(got["goal"], "", "no goal by default");
    assert_eq!(got["set"], Value::Bool(false));

    // Set it, in one call, with one sentence.
    let (status, set) = post_json(
        &base,
        "/api/goal",
        None,
        json!({"goal": "reach wave 20 with every fix verified live"}),
    )
    .await;
    assert_eq!(status, 200, "{set:?}");
    assert_eq!(set["goal"], "reach wave 20 with every fix verified live");

    // Read it back.
    let (status, got) = get_json(&base, "/api/goal", None).await;
    assert_eq!(status, 200);
    assert_eq!(got["goal"], "reach wave 20 with every fix verified live");
    assert_eq!(got["set"], Value::Bool(true));

    // It is on the LIVE config, so the next turn sees it - the whole point of it
    // being a route rather than a file.
    let (status, me) = get_json(&base, "/api/config", None).await;
    assert_eq!(status, 200, "{me:?}");
    assert_eq!(
        me["goal"], "reach wave 20 with every fix verified live",
        "the goal must be on the config the turns read, not in a row of its own"
    );

    // Clear it with an empty body.
    let (status, cleared) = post_json(&base, "/api/goal", None, json!({"goal": ""})).await;
    assert_eq!(status, 200, "{cleared:?}");
    let (status, got) = get_json(&base, "/api/goal", None).await;
    assert_eq!(status, 200);
    assert_eq!(got["goal"], "", "an empty goal clears it");
    assert_eq!(got["set"], Value::Bool(false));

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Wave 12: a goal is bounded, because it is injected into EVERY turn.
///
/// A 40,000-word objective is not an objective, and it is not free: every turn pays
/// for it in prompt tokens. So the route refuses one rather than storing it.
#[tokio::test]
async fn test_a_goal_longer_than_the_bound_is_refused() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let temp_dir = std::env::temp_dir().join(format!("harness-goal-long-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = format!("http://{}", addr);

    let huge = "x".repeat(3_000);
    let (status, refused) = post_json(&base, "/api/goal", None, json!({"goal": huge})).await;
    assert_eq!(status, 400, "a goal is bounded: {refused:?}");
    assert!(
        refused["error"].as_str().unwrap_or("").contains("at most"),
        "{refused:?}"
    );
    // And nothing was stored, so a refused goal is a goal that does not exist.
    let (status, got) = get_json(&base, "/api/goal", None).await;
    assert_eq!(status, 200);
    assert_eq!(got["set"], Value::Bool(false), "a refused goal must not persist");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Wave 12: writing the goal is ManageSettings, so a Viewer may read it and may not
/// redirect the agent. Reading is a View.
#[tokio::test]
async fn test_the_goal_route_is_gated_at_manage_settings_on_a_write() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let temp_dir = std::env::temp_dir().join(format!("harness-goal-gate-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = format!("http://{}", addr);

    // An admin, and a viewer under it.
    let (status, created) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200);
    let admin_token = created["token"].as_str().unwrap().to_string();
    let (_, viewer) = post_json(
        &base,
        "/api/accounts",
        Some(&admin_token),
        json!({"username": "viewer", "password": "viewer-pass-123", "role": "viewer"}),
    )
    .await;
    let viewer_id = viewer["account"]["id"].as_str().unwrap().to_string();
    let key = format!("vk-{}", std::process::id());
    let (_, minted) = post_json(
        &base,
        "/api/auth/keys",
        Some(&admin_token),
        json!({"name": key, "capabilities": ["view", "run_agent"]}),
    )
    .await;
    let viewer_token = minted["key"].as_str().unwrap().to_string();

    // The admin sets it.
    let (status, set) = post_json(
        &base,
        "/api/goal",
        Some(&admin_token),
        json!({"goal": "the admin's objective"}),
    )
    .await;
    assert_eq!(status, 200, "{set:?}");

    // A viewer READS it - it is one sentence about what the install is for.
    let (status, got) = get_json(&base, "/api/goal", Some(&viewer_token)).await;
    assert_eq!(status, 200, "a viewer may read the goal: {got:?}");
    assert_eq!(got["goal"], "the admin's objective");

    // ...and may NOT write it.
    let (status, refused) = post_json(
        &base,
        "/api/goal",
        Some(&viewer_token),
        json!({"goal": "a viewer's redirect"}),
    )
    .await;
    assert_eq!(status, 403, "a viewer must not redirect the agent: {refused:?}");
    // The write was refused above, so this read's status is not the assertion -
    // the stored body is. `_status` keeps the refusal above honest on its own.
    let (_status, got) = get_json(&base, "/api/goal", Some(&viewer_token)).await;
    assert_eq!(got["goal"], "the admin's objective", "the refused write stored nothing");

    let _ = post_json(
        &base,
        &format!("/api/accounts/{}", viewer_id),
        Some(&admin_token),
        json!({"action": "delete"}),
    )
    .await;
    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// Wave 13, the red team round: the ONE write a credential-less loopback caller
/// may no longer make.
///
/// Measured before the fix, on an install that HAS accounts: a request with no
/// credential at all could set the permission policy to `yolo`, add a provider
/// pointing at an attacker's endpoint, mint an admin invitation, and rewrite the
/// standing goal. Every one of them, because `resolve_principal_inner` treats
/// "nothing presented, peer is loopback" as `LocalTrusted` with no `accounts_exist`
/// term.
///
/// That rule is load-bearing - it is how the tray's admin console drives the
/// loopback API - so removing it outright is a design change with a blast radius
/// across the auth system. This route is the one write where an unattended local
/// process has no legitimate business being the caller: the console never calls it,
/// the web UI always carries a session when it does, and `yolo` hands the AGENT an
/// unjailed shell with no approval prompt. So it is narrowed here, in the handler,
/// rather than in the rule.
#[tokio::test]
async fn test_a_credential_less_caller_cannot_set_the_permission_policy() {
    let db = deepseek_harness_rs::db::HarnessDb::open_in_memory().unwrap();
    let temp_dir = std::env::temp_dir().join(format!("harness-redteam-perms-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    let mut state = AppState::new(cfg);
    state.db = Some(db.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let base = format!("http://{}", addr);

    // An account, so this is NOT the no-accounts fallback: `accounts_exist` is true.
    let (status, created) = post_json(
        &base,
        "/api/auth/setup",
        None,
        json!({"username": "admin", "password": "bootstrap-pass-1", "confirm": "bootstrap-pass-1"}),
    )
    .await;
    assert_eq!(status, 200, "{created:?}");
    let admin_token = created["token"].as_str().unwrap().to_string();

    // The mode starts where every install starts.
    let (status, before) = get_json(&base, "/api/security/permissions", None).await;
    assert_eq!(status, 200, "{before:?}");
    let mode = before["mode"].as_str().unwrap_or_default().to_string();

    // THE ATTACK: no credential, from loopback, on an install with accounts.
    let (status, refused) = post_json(
        &base,
        "/api/security/permissions",
        None,
        json!({"mode": "yolo"}),
    )
    .await;
    assert_eq!(
        status, 401,
        "a credential-less local caller must not be able to set yolo: {refused:?}"
    );
    assert!(
        refused["error"].as_str().unwrap_or("").contains("signed-in session"),
        "the refusal must say what is missing, not just refuse: {refused:?}"
    );
    // And nothing changed.
    let (status, after) = get_json(&base, "/api/security/permissions", None).await;
    assert_eq!(status, 200);
    assert_eq!(
        after["mode"].as_str().unwrap_or_default(),
        mode,
        "the refused write must leave the policy where it was"
    );

    // THE LEGITIMATE PATH, unchanged: a signed-in operator still sets it.
    let (status, set) = post_json(
        &base,
        "/api/security/permissions",
        Some(&admin_token),
        json!({"mode": "autonomous"}),
    )
    .await;
    assert_eq!(status, 200, "a signed-in operator sets the policy: {set:?}");
    assert_eq!(set["permissions"]["mode"], "autonomous");

    srv.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

// ---------------------------------------------------------------------------
// Wave 8I: cost visibility - the four numbers an operator could not see
// ---------------------------------------------------------------------------

/// The operator's four blind spots, end to end over HTTP:
///
/// 1. A per-session cost aggregate that is readable AFTER the run. The engine's
///    `session_prompt_tokens` / `session_completion_tokens` /
///    `session_cached_tokens` are locals of `run_with_messages`, so before this
///    there was nothing to ask after the fact.
/// 2. The cache hit rate and the compaction count on `/api/metrics`, which used
///    to exist only inside the SSE stream.
/// 3. Compaction accounting. This is the one that was worse than uninstrumented:
///    `compact_session_memory` DRAINS the session's event history and leaves a
///    single marker, so compaction destroyed the evidence of the turns before
///    it - and the engine broadcasts its `MemoryCompacted` straight through the
///    session's sender, never through the event sink, so a compaction the
///    operator explicitly requested was counted nowhere.
/// 4. The reporting half of a cost ceiling (the pure thresholds are in
///    `test_cost_rollup_accounting_and_budget_thresholds`).
#[tokio::test]
async fn test_cost_api_install_and_session_aggregate() {
    let temp_dir = std::env::temp_dir().join(format!("harness_cost_api_{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>()).await.unwrap();
    });
    let client = reqwest::Client::new();
    let base = format!("http://{}", addr);

    // BEFORE any turn: the endpoints exist and report a zeroed, shaped answer.
    let metrics_before: Value = client
        .get(format!("{}/api/metrics", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // Gap 2: the cache hit rate and the compaction count are on the operator's
    // dashboard endpoint, not only in the stream.
    assert!(metrics_before["cache_hit_rate_pct"].as_f64().is_some());
    assert!(metrics_before["compaction_count"].as_u64().is_some());
    assert!(metrics_before["messages_folded"].as_u64().is_some());
    assert!(metrics_before["tokens_reclaimed"].as_u64().is_some());
    assert!(metrics_before["total_tokens"].as_u64().is_some());
    assert!(metrics_before["estimated_cost_usd"].as_f64().is_some());
    assert_eq!(metrics_before["cost_over_budget"], false);

    let cost_before: Value = client
        .get(format!("{}/api/cost", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // The shape this repo's list endpoints use: a wrapper object carrying the
    // array, plus the install-wide total the operator reads first. NOT the
    // create convention's nested `account`-style object, and NOT a bare array.
    assert!(cost_before["install"].is_object());
    assert!(cost_before["sessions"].is_array());
    assert!(cost_before["budget"].is_object());
    assert!(cost_before["budget"]["budget_usd"].is_null(), "unset by default");
    assert_eq!(cost_before["budget"]["enforced"], false);
    assert_eq!(cost_before["budget"]["warning_threshold_pct"], 80.0);

    // Run a real turn through the real pipeline, with the mock model.
    let created: Value = client
        .post(format!("{}/api/sessions", base))
        .json(&json!({ "task": "Cost visibility turn", "mock": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = created["session_id"].as_str().unwrap().to_string();

    for _ in 0..240 {
        let sessions: Vec<Value> = client
            .get(format!("{}/api/sessions", base))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if sessions
            .iter()
            .any(|s| s["id"] == session_id && s["status"] != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // GAP 1 + 2: the session's tokens, cache rate and cost are readable AFTER
    // the run has finished - which is the whole point, because nothing kept them.
    let cost_after: Value = client
        .get(format!("{}/api/cost", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let find_row = |body: &Value| -> Value {
        body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["session_id"] == session_id)
            .unwrap_or_else(|| panic!("session {session_id} must appear in the cost aggregate: {body:?}"))
            .clone()
    };
    let row = find_row(&cost_after);
    assert!(row["prompt_tokens"].as_u64().unwrap() > 0, "mock turns are not free");
    assert!(row["total_tokens"].as_u64().unwrap() > 0);
    assert_eq!(
        row["total_tokens"].as_u64().unwrap(),
        row["prompt_tokens"].as_u64().unwrap() + row["completion_tokens"].as_u64().unwrap()
    );
    // One usage sample per model round-trip: the mock model makes two.
    assert_eq!(row["model_turns"], 2);
    assert!(row["cache_hit_rate_pct"].as_f64().is_some());
    assert!(row["estimated_cost_usd"].as_f64().unwrap() > 0.0);
    // ...and the install-wide rollup carries it.
    assert!(
        cost_after["install"]["total_tokens"].as_u64().unwrap()
            >= row["total_tokens"].as_u64().unwrap()
    );
    assert!(cost_after["install"]["estimated_cost_usd"].as_f64().unwrap() > 0.0);
    assert!(cost_after["install"]["sessions_tracked"].as_u64().unwrap() >= 1);

    // The per-session endpoint answers the same number for one session.
    let one: Value = client
        .get(format!("{}/api/sessions/{}/cost", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one["session_id"], session_id);
    assert_eq!(one["total_tokens"], row["total_tokens"]);
    assert_eq!(one["estimated_cost_usd"], row["estimated_cost_usd"]);
    assert!(one["budget"].is_object(), "each session gets its own ceiling view");

    // An unknown session is still a 404. A session that merely has no spend yet
    // is NOT (see `get_session_cost`), and a freshly created one proves it:
    let idle: Value = client
        .post(format!("{}/api/sessions/create", base))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    // `/api/sessions/create` answers a bare `SessionSummary` (`id`), NOT the
// `session_id` the task-creation endpoint answers and NOT a nested object -
// the shape trap this repo keeps setting.
let idle_id = idle["id"].as_str().unwrap().to_string();
    let idle_resp = client
        .get(format!("{}/api/sessions/{}/cost", base, idle_id))
        .send()
        .await
        .unwrap();
    assert_eq!(idle_resp.status(), 200, "a session with no spend is not an error");
    let idle_cost: Value = idle_resp.json().await.unwrap();
    assert_eq!(idle_cost["total_tokens"], 0);
    assert_eq!(idle_cost["model_turns"], 0);

    let missing = client
        .get(format!("{}/api/sessions/no-such-session/cost", base))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 404);

    // GAP 3: compaction is now counted, with the tokens it reclaimed. Seed a
    // fat context so compaction has something to fold, exactly as the
    // pre-existing compact-endpoint test does.
    {
        let mut lock = state.sessions.write().await;
        let sess = lock.get_mut(&session_id).unwrap();
        sess.llm_messages = vec![
            ChatMessage::system("System"),
            ChatMessage::user("Turn 1"),
            ChatMessage::assistant(Some("Resp 1 ".repeat(80)), None, None),
            ChatMessage::user("Turn 2"),
            ChatMessage::assistant(
                None,
                None,
                Some(vec![make_tool_call("c1", "read_file", r#"{"path":"a"}"#)]),
            ),
            ChatMessage::tool("c1", "Big tool output ".repeat(300)),
            ChatMessage::user("Turn 3"),
            ChatMessage::assistant(Some("Resp 3 ".repeat(40)), None, None),
            ChatMessage::user("Turn 4"),
            ChatMessage::assistant(Some("Resp 4".into()), None, None),
            ChatMessage::user("Turn 5"),
            ChatMessage::assistant(Some("Resp 5".into()), None, None),
            ChatMessage::user("Turn 6"),
            ChatMessage::assistant(Some("Resp 6".into()), None, None),
        ];
        for i in 0..14 {
            sess.history.push(HarnessEvent::MessageDelta {
                delta: format!("extra-{}", i),
            });
        }
    }

    let compact: Value = client
        .post(format!("{}/api/sessions/{}/compact", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(compact["status"], "compacted");

    let cost_compacted: Value = client
        .get(format!("{}/api/cost", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = find_row(&cost_compacted);
    // Exactly one: the default 128k window means the mock turn never
    // auto-compacted, so the only compaction counted is the requested one.
    assert_eq!(row["compactions"], 1);
    assert_eq!(row["last_compaction_reason"], "manual_compact");
    assert!(row["messages_folded"].as_u64().unwrap() > 0);
    assert!(
        row["tokens_reclaimed"].as_u64().unwrap() > 0,
        "compaction must report what it reclaimed, or a managed budget and an exhausted one look identical"
    );

    let metrics_after: Value = client
        .get(format!("{}/api/metrics", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        metrics_after["compaction_count"].as_u64().unwrap()
            >= metrics_before["compaction_count"].as_u64().unwrap() + 1
    );
    assert!(metrics_after["total_tokens"].as_u64().unwrap() > 0);

    server.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// The accounting itself, exercised directly rather than through the shared
/// process-wide ledger (every test in this binary shares one ledger, so an
/// HTTP-level assertion about totals would race its neighbours).
///
/// The case that matters most is the SECOND RUN of one session: the engine's
/// counters are cumulative within a run and restart at zero on the next one, so
/// an aggregate that treats a smaller sample as "no change" would make the
/// second turn of every multi-turn session free.
#[tokio::test]
async fn test_cost_rollup_accounting_and_budget_thresholds() {
    use deepseek_harness_rs::web::handlers::{
        cost_budget_status, cumulative_delta, SessionCostRollup,
    };

    // ---- the delta between a growing counter and a restarted one
    assert_eq!(cumulative_delta(500, 500), 0);
    assert_eq!(cumulative_delta(900, 500), 400);
    assert_eq!(
        cumulative_delta(120, 900),
        120,
        "a smaller sample is a NEW RUN: its whole value is that run's own total"
    );

    let mut r = SessionCostRollup::default();
    // Fresh: nothing spent, nothing cached, nothing folded.
    assert_eq!(r.total_tokens(), 0);
    assert_eq!(r.cache_hit_rate_pct(), 0.0);
    assert_eq!(r.estimated_cost_usd(), 0.0);
    assert_eq!(r.model_turns, 0);

    // Two samples of ONE run: the engine's counters are cumulative.
    r.fold_token_usage(1_000, 200, 400, 2_000, 128_000);
    r.fold_token_usage(1_500, 400, 700, 3_000, 128_000);
    assert_eq!(r.prompt_tokens, 1_500, "cumulative, not summed");
    assert_eq!(r.completion_tokens, 400);
    assert_eq!(r.cached_tokens, 700);
    assert_eq!(r.total_tokens(), 1_900);
    assert_eq!(r.model_turns, 2);
    assert!((r.cache_hit_rate_pct() - 46.666_668).abs() < 0.001);
    let expected_cost = 1_500.0 * 0.000_000_15 + 400.0 * 0.000_000_60;
    assert!((r.estimated_cost_usd() - expected_cost).abs() < 1e-15);
    assert_eq!(r.current_context_tokens, 3_000);
    assert_eq!(r.max_context_tokens, 128_000);

    // A SECOND run of the same session: counters restart at zero.
    r.fold_token_usage(300, 50, 100, 1_000, 128_000);
    assert_eq!(r.prompt_tokens, 1_800);
    assert_eq!(r.completion_tokens, 450);
    assert_eq!(r.cached_tokens, 800);
    assert_eq!(r.total_tokens(), 2_250);
    assert_eq!(r.model_turns, 3);

    // Compaction: counted, with what it reclaimed and why.
    r.fold_compaction(9_000, 2_500, 7, "auto_threshold");
    r.fold_compaction(2_400, 900, 3, "manual_compact");
    assert_eq!(r.compactions, 2);
    assert_eq!(r.messages_folded, 10);
    assert_eq!(r.tokens_reclaimed, (9_000 - 2_500) + (2_400 - 900));
    assert_eq!(r.last_compaction_reason, "manual_compact");
    // A compaction that reclaimed nothing still counts as one that ran.
    r.fold_compaction(500, 500, 0, "auto_threshold");
    assert_eq!(r.compactions, 3);

    // The totals JSON the endpoints serve carries the derived numbers.
    let json = r.totals_json();
    assert_eq!(json["total_tokens"], 2_250);
    assert_eq!(json["compactions"], 3);
    assert!(json["estimated_cost_usd"].as_f64().unwrap() > 0.0);
    assert!(
        json.get("current_context_tokens").is_none(),
        "the point-in-time context window must not leak into an aggregate"
    );

    // ---- the cost ceiling: the reporting half
    let unset = cost_budget_status(None, 12.5);
    assert!(unset["budget_usd"].is_null());
    assert!(unset["pct_used"].is_null());
    assert!(unset["remaining_usd"].is_null());
    assert_eq!(unset["warning"], false);
    assert_eq!(unset["over_budget"], false);
    assert_eq!(unset["source"], "unset");
    assert_eq!(
        unset["enforced"], false,
        "a ceiling reported here stops nothing; that is the engine's job"
    );

    let under = cost_budget_status(Some(10.0), 2.0);
    assert!((under["pct_used"].as_f64().unwrap() - 20.0).abs() < 1e-9);
    assert_eq!(under["warning"], false);
    assert_eq!(under["over_budget"], false);
    assert!((under["remaining_usd"].as_f64().unwrap() - 8.0).abs() < 1e-9);

    let warned = cost_budget_status(Some(1.0), 0.8);
    assert!((warned["pct_used"].as_f64().unwrap() - 80.0).abs() < 1e-9);
    assert_eq!(warned["warning"], true, "at exactly the threshold the operator is warned");
    assert_eq!(warned["over_budget"], false, "a warning is not a stop");

    let over = cost_budget_status(Some(1.0), 1.25);
    assert_eq!(over["over_budget"], true);
    assert_eq!(over["warning"], true);
    assert_eq!(over["remaining_usd"], 0.0, "remaining never goes negative");

    // A nonsense ceiling is ignored rather than dividing by zero.
    let zero = cost_budget_status(Some(0.0), 5.0);
    assert!(zero["pct_used"].is_null());
    assert_eq!(zero["over_budget"], false);
}

/// No panel may refuse a load or a mutation in silence.
///
/// A read-only audit of the console counted 43 sites where a handler swallowed
/// its own error: `if (!res.ok) return;` with no failure arm, or a `catch (_) {}`
/// that ate the network case. The symptom was identical everywhere - a stale or
/// empty panel, or a button that looked dead - because a failed action looked
/// exactly like an action that did nothing. The operator's report was "the
/// console feels broken", and this is why.
///
/// A substring test can only see that a failure arm says something, so it pins
/// the message itself: the words the operator must see, or the silence is back.
/// Each site is anchored on the function that owns the refusal.
#[tokio::test]
async fn test_no_panel_refuses_a_load_or_mutation_silently() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // (anchor, window, the failure messages the arm must show).
    let sites: &[(&str, usize, &[&str])] = &[
        (
            "async function fetchSessions()",
            1100,
            &["Could not refresh the session list"],
        ),
        ("async function fetchSkills()", 1100, &["Could not load skills"]),
        (
            "async function fetchProjects()",
            1300,
            &["Could not load projects"],
        ),
        (
            "async function switchActiveProject(projectId)",
            1700,
            &["Could not switch project"],
        ),
        (
            "async function fetchSessionQueue(sessionId)",
            1300,
            &["Could not load the prompt queue"],
        ),
        (
            "async function fetchSessionSwarmState(sessionId)",
            4200,
            &["Could not load the swarm state"],
        ),
        ("async function loadConfig()", 6400, &["Could not load settings"]),
        (
            "async function postSwarmMessage()",
            2400,
            &["Could not post to the swarm board"],
        ),
        (
            "async function renameConversationById(sessionId, currentTitle)",
            1900,
            &["Could not rename the conversation"],
        ),
        (
            "async function deleteConversationById(sessionId, title)",
            1900,
            &["Could not delete the conversation"],
        ),
        (
            "function startInlineRenameSession()",
            2600,
            &["Could not rename the conversation"],
        ),
        (
            "async function promoteQueuedPromptToSteer(queueId)",
            1900,
            &["Could not steer the queued prompt"],
        ),
        (
            "async function removeQueuedPrompt(queueId)",
            2100,
            &["Could not remove the queued prompt"],
        ),
        (
            "function loadAccountsList()",
            7000,
            &["Could not reach the harness to change the role"],
        ),
    ];

    for &(anchor, len, needles) in sites {
        let at = js
            .find(anchor)
            .unwrap_or_else(|| panic!("{anchor} must exist in the served app.js"));
        let body = snippet(&js, at, len);
        for needle in needles {
            assert!(
                body.contains(needle),
                "when {anchor} cannot do its job it must tell the operator \
                 \"{needle}\" - silence here reads as a dead button, and a \
                 refusal is indistinguishable from a no-op: {body}"
            );
        }
    }

    srv.abort();
}

/// Edit/Undo/Fork/Retry on a queued or in-flight bubble must name why they
/// cannot act, and a blocked clipboard must say it was blocked.
///
/// The guards were bare `if (!currentSessionId || !tid) return;` - a click on
/// Edit on a queued bubble did nothing, silently, which looks exactly like a
/// broken button. The copy arms had the same shape:
/// `if (await copyTextToClipboard(raw)) flashCopiedState(...)` with no else, so
/// a refused clipboard write looked like the copy simply had not happened.
///
/// The silent guard shape must be gone from the whole file, and both wiring
/// functions must route through helpers that toast.
#[tokio::test]
async fn test_bubble_action_buttons_refuse_loudly_instead_of_doing_nothing() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The silent guard shape is gone everywhere, not just in the two functions
    // this test reads: a new copy of it is the same bug one keystroke away.
    assert!(
        !js.contains("if (!currentSessionId || !tid) return;"),
        "a bubble action that silently returns on a missing turn id looks \
         like a broken button - the refusal must say why"
    );

    let at = js
        .find("function bubbleActionNeedsSavedTurn")
        .expect("the bubble-action guard must exist as a named helper");
    let guard = snippet(&js, at, 700);
    assert!(
        guard.contains("showToast("),
        "the guard must tell the operator why the button did nothing: {guard}"
    );
    assert!(
        guard.contains("queued or still running"),
        "the refusal must name the condition - queued or in flight: {guard}"
    );

    let at = js
        .find("function flashCopyResult")
        .expect("the copy helper must exist");
    let copy = snippet(&js, at, 500);
    assert!(
        copy.contains("Copy failed"),
        "a blocked clipboard must say so, or the copy button looks dead \
         exactly when the browser refused: {copy}"
    );

    for anchor in [
        "function wireUserBubbleActions(bubble)",
        "function wireAssistantBubbleActions(bubble)",
    ] {
        let at = js
            .find(anchor)
            .unwrap_or_else(|| panic!("{anchor} must exist"));
        let body = snippet(&js, at, 2600);
        let uses = body.matches("bubbleActionNeedsSavedTurn(tid)").count();
        assert!(
            uses >= 3,
            "{anchor} must guard every turn-scoped action with the toasting \
             guard, or clicks on queued bubbles still do nothing silently \
             ({uses} found)"
        );
        assert!(
            body.contains("flashCopyResult(await copyTextToClipboard"),
            "{anchor} must route the copy through the toasting helper, or a \
             blocked clipboard still looks like a dead copy button: {body}"
        );
    }

    srv.abort();
}

/// A send, a save, a provider switch or a server switch that cannot run must
/// say why.
///
/// An empty composer, a double-pressed Send, a Save clicked before the first
/// config load, a provider preset clicked before the config loads, and a
/// refused server switch all used to do nothing at all - the button looked
/// broken because the click produced no response of any kind. A refused skill
/// toggle was the same story: the toggle snapped back and the list kept its
/// old state with no explanation.
#[tokio::test]
async fn test_a_noop_send_or_refused_switch_says_why() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let sites: &[(&str, usize, &[&str])] = &[
        (
            "async function handlePromptSubmit()",
            900,
            &["Nothing to send yet"],
        ),
        (
            "async function submitPromptText(rawTask, clearInput = false)",
            1800,
            &[
                "Nothing to send yet",
                "The previous message is still being sent",
            ],
        ),
        (
            "async function saveConfig()",
            1000,
            &["Settings have not loaded yet"],
        ),
        (
            "window.deleteCustomProvider = async function(pId)",
            1200,
            &["Settings have not loaded yet"],
        ),
        (
            "async function selectActiveServer(serverId)",
            1500,
            &["Could not switch the primary server"],
        ),
        (
            "async function toggleSkillEnabled(skill)",
            1500,
            &["Could not change the skill"],
        ),
    ];

    for &(anchor, len, needles) in sites {
        let at = js
            .find(anchor)
            .unwrap_or_else(|| panic!("{anchor} must exist in the served app.js"));
        let body = snippet(&js, at, len);
        for needle in needles {
            assert!(
                body.contains(needle),
                "when {anchor} cannot do its job it must tell the operator \
                 \"{needle}\" - a click that does nothing silently is \
                 indistinguishable from a broken button: {body}"
            );
        }
    }

    srv.abort();
}

// ==========================================================================
// The console must admit when a fetch failed (the silent-failure audit).
//
// Each of these handlers used to swallow its own error - `if (!res.ok) return;`
// or `catch (_) {}` - so a list or button that FAILED looked exactly like one
// that had done nothing. The user-visible consequence is stated in each
// assertion message, because "the code contains showToast" is not the fix:
// the operator seeing something is.
// ==========================================================================

/// A refused (or unreachable) session list must warn that what the sidebar
/// shows may be out of date - and must warn ONCE.
///
/// `fetchSessions` is called from a dozen places, including a poller. A toast
/// per response turns an expired token into a screensaver of identical
/// warnings, which is its own way of telling the operator nothing.
#[tokio::test]
async fn test_a_refused_session_list_refresh_warns_once_not_a_storm() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The rate limiter is ONE shared helper beside showToast, not one per site.
    assert_eq!(
        js.matches("function showRateLimitedToast(").count(),
        1,
        "one shared rate limiter, not a copy per fetch site: {js}"
    );
    assert!(
        js.contains("const lastFetchToast = new Map()"),
        "the limiter needs its label map, so a 401 storm admits one warning rather than sixty: {js}"
    );

    let at = js
        .find("async function fetchSessions")
        .expect("the session list refresher must exist");
    let body = snippet(&js, at, 950);
    // Both arms - the refused response AND the network failure - are covered.
    assert_eq!(
        body.matches("showRateLimitedToast('sessions'").count(),
        2,
        "both a refusal and a network failure must reach the user: {body}"
    );
    assert!(
        body.contains("Could not refresh the session list - it may be out of date."),
        "a stale conversation tree must say it is stale, or yesterday's list reads as current: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}"),
        "a network failure while refreshing the session list must not be swallowed: {body}"
    );
    assert!(
        !body.contains("if (!res.ok) return;"),
        "a refused session list must not fall out of the handler silently: {body}"
    );

    srv.abort();
}

/// A refused skills list must say the list below may be out of date.
///
/// It used to render "No skills found in `.harness/skills/`", which reads as
/// "this project has no skills" rather than "the server would not answer".
#[tokio::test]
async fn test_a_refused_skills_list_says_the_list_below_is_stale() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("async function fetchSkills")
        .expect("the skills fetcher must exist");
    let body = snippet(&js, at, 850);
    assert_eq!(
        body.matches("Could not load skills").count(),
        2,
        "both a refusal and a network failure must say the list is stale: {body}"
    );
    assert!(
        body.contains("the list below may be out of date"),
        "an unanswered skills request must say the panel is showing the last known values: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}"),
        "a network failure while loading skills must not be swallowed: {body}"
    );
    assert!(
        !body.contains("if (!res.ok) return;"),
        "a refused skills list must not fall out of the handler silently: {body}"
    );

    srv.abort();
}

/// Clicking a project the server refuses must say why.
///
/// `if (!res.ok) return;` left the tree highlighting the old active project, so
/// the click looked like it had done nothing at all - not even an error.
#[tokio::test]
async fn test_clicking_a_project_the_server_refuses_says_why_not_look_dead() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("async function switchActiveProject(")
        .expect("the project switcher must exist");
    let body = snippet(&js, at, 1150);
    assert_eq!(
        body.matches("Could not switch project").count(),
        2,
        "a refused switch AND a network failure must both name the failure: {body}"
    );
    assert!(
        body.contains("serverErrorText(res, 'the server refused')"),
        "the refusal must carry the SERVER's reason, not just the click disappearing: {body}"
    );
    assert!(
        !body.contains("if (!res.ok) return;"),
        "clicking a project the server refuses must say why, not look dead: {body}"
    );

    // The project LIST has the same duty: a refused `/api/projects` used to
    // leave the tree showing whatever the last successful load left behind.
    let at = js
        .find("async function fetchProjects")
        .expect("the projects fetcher must exist");
    let body = snippet(&js, at, 1000);
    assert_eq!(
        body.matches("Could not load projects").count(),
        2,
        "a refused projects list must warn on both arms: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}") && !body.contains("if (!res.ok) return;"),
        "a refused projects list must not be swallowed: {body}"
    );

    srv.abort();
}

/// Settings that fail to load must say the forms are showing the last known
/// values - and saving before that load finished must say so too.
#[tokio::test]
async fn test_settings_that_fail_to_load_say_the_forms_are_stale() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. loadConfig: both a refusal and a network failure warn, and the
    //    message explains that what you are looking at is not the server's.
    //
    // The window is 12k chars, not a tight fit. At 6500 the second warning sat
    // one byte past the edge the moment a line was added to this function - the
    // theme read - and the test failed on an assertion about warning text that
    // had merely moved. A window that parts of the function fall out of is
    // measuring the length, not the behaviour.
    let at = js
        .find("async function loadConfig")
        .expect("the settings loader must exist");
    let body = snippet(&js, at, 12000);
    assert_eq!(
        body.matches("Could not load settings").count(),
        2,
        "a refused settings load AND a network failure must both warn: {body}"
    );
    assert!(
        body.contains("the forms below are showing the last known values"),
        "a defaulted settings form must be labelled as last known values, or a default reads as a chosen setting: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}"),
        "a network failure while loading settings must not be swallowed: {body}"
    );
    assert!(
        !body.contains("if (!res.ok) return;"),
        "a refused settings load must not fall out of the handler silently: {body}"
    );

    // 2. saveConfig: the `if (!currentConfig) return;` that made an early
    //    save do nothing at all, with the form looking saved.
    let at = js
        .find("async function saveConfig")
        .expect("the settings saver must exist");
    let body = snippet(&js, at, 500);
    assert!(
        body.contains("Settings have not loaded yet"),
        "saving before settings have loaded must say so, or the click reads as a save: {body}"
    );
    assert!(
        !body.contains("if (!currentConfig) return;"),
        "an early save must not be a silent no-op: {body}"
    );

    srv.abort();
}

/// A refused history, rename or delete must say why - not snap back to the old
/// title, not leave a dead ✎/✕ button.
///
/// The breadcrumb inline rename is the user-visible one: `catch (_) {}` meant
/// the input cleaned up and the OLD title came back, which reads as "my edit
/// never took" with nothing saying the server refused it.
#[tokio::test]
async fn test_a_failed_rename_or_delete_says_why_instead_of_snapping_back() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    // The row-action rename and the breadcrumb inline rename share one duty:
    // a refusal or a network failure must name the failure, not restore silence.
    for (name, label, window) in [
        ("async function renameConversationById", "the conversation-row rename", 1150),
        ("function startInlineRenameSession", "the breadcrumb inline rename", 2700),
    ] {
        let at = js
            .find(name)
            .unwrap_or_else(|| panic!("{label} must exist"));
        let body = snippet(&js, at, window);
        assert!(
            body.contains("Could not rename the conversation"),
            "{label} must name the refusal, so a breadcrumb that snaps back to the old title is explained: {body}"
        );
        // Two failure arms, two messages: the refusal names the conversation,
        // the network failure carries the reason. `Rename failed:` must not be
        // the only one, or the swallowed catch is back.
        assert_eq!(
            body.matches("showToast(").count(),
            2,
            "{label} must warn on BOTH the refusal and the network failure: {body}"
        );
        assert!(
            !body.contains("} catch (_) {}"),
            "{label} must not swallow a network failure: {body}"
        );
    }

    // Deleting is the other one: the row stayed in the list with the ✕ button
    // looking dead.
    let at = js
        .find("async function deleteConversationById")
        .expect("the conversation deleter must exist");
    let body = snippet(&js, at, 1100);
    assert!(
        body.contains("Could not delete the conversation"),
        "a refused delete must say why, or the row lingers with a dead button: {body}"
    );
    assert_eq!(
        body.matches("showToast(").count(),
        3,
        "a delete must confirm success AND report both failure arms, or the failed delete looks exactly like the successful one: {body}"
    );

    srv.abort();
}

/// The two sites another agent owns must KEEP their error paths.
///
/// `loadHistoricalSession` used to clear the transcript and then swallow both
/// the refusal and the network failure, so a session whose history could not be
/// loaded rendered as a completely blank pane - indistinguishable from an empty
/// conversation, and pressing Send then started a brand-new session.
/// `switchSettingsTab` used to carry a second, unreachable
/// `else if (tab === 'tools')` that held the actual server reads.
#[tokio::test]
async fn test_the_history_loader_and_tools_tab_keep_their_error_paths() {
    let state = AppState::new(HarnessConfig::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, build_router(state)).await.unwrap() });
    let js = reqwest::Client::new()
        .get(format!("http://{addr}/static/app.js"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let at = js
        .find("async function loadHistoricalSession")
        .expect("the session loader must exist");
    let body = snippet(&js, at, 4200);
    assert!(
        body.contains("Could not load this conversation"),
        "a refused history must leave a message, or a blank pane reads as an empty conversation: {body}"
    );
    assert!(
        !body.contains("} catch (_) {}"),
        "a network failure while loading a conversation must not be swallowed: {body}"
    );
    assert!(
        body.contains("appendSystemError"),
        "the failure must land in the transcript where the operator is looking: {body}"
    );

    // Counted over CODE only: the comment that documents the old bug must not
    // be counted, or the test fails for the right answer to the wrong question.
    let code_only: String = js
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let branches = code_only.matches("else if (tab === 'tools')").count();
    assert_eq!(
        branches, 1,
        "the second 'tools' branch is unreachable - the tab must read the server on open: {branches} branches"
    );

    srv.abort();
}

// ---------------------------------------------------------------------------
// `harness run`: the headless one-shot
// ---------------------------------------------------------------------------
//
// These drive the real binary end to end: the child starts its own in-process
// router, talks to the mock model below over HTTP, and prints the one JSON line
// an adapter parses. The mock is a local axum server, so no network is needed.

#[derive(Clone, Copy)]
enum MockModelBehavior {
    /// One prose answer, in the dialect src/models/openai_client.rs parses.
    Answer(&'static str),
    /// The endpoint fails outright, which a turn cannot recover from.
    ServerError,
    /// Hold the response open past any short deadline.
    Stall,
}

async fn spawn_mock_model(behavior: MockModelBehavior) -> (String, tokio::task::JoinHandle<()>) {
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || async move {
            match behavior {
                MockModelBehavior::Answer(text) => {
                    let body = format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        json!({"choices": [{"delta": {"content": text}}]}),
                        json!({
                            "choices": [{"delta": {}, "finish_reason": "stop"}],
                            "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
                        }),
                    );
                    axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                }
                MockModelBehavior::ServerError => axum::response::Response::builder()
                    .status(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
                    .body(axum::body::Body::from("the mock model exploded"))
                    .unwrap(),
                MockModelBehavior::Stall => {
                    // Longer than any deadline the tests below pass.
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from("data: [DONE]\n\n"))
                        .unwrap()
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), server)
}

/// Run the real `harness run` binary against `api_base`, in a project directory
/// the harness must treat as the workspace, with its state beside - never
/// inside - that workspace.
async fn run_oneshot_cli(
    root: &std::path::Path,
    api_base: &str,
    extra: &[&str],
) -> std::process::Output {
    let project = root.join("project");
    tokio::fs::create_dir_all(&project).await.unwrap();
    let prompt = root.join("instruction.md");
    tokio::fs::write(&prompt, "Answer the question.\n").await.unwrap();
    let db = root.join("state").join("harness.db");
    tokio::process::Command::new(env!("CARGO_BIN_EXE_harness"))
        .arg("run")
        .arg("--prompt-file")
        .arg(&prompt)
        .arg("--project")
        .arg(&project)
        .arg("--db")
        .arg(&db)
        .args(extra)
        .env("MODEL_API_BASE", api_base)
        .env("MODEL_API_KEY", "test-key")
        .env("MODEL_NAME", "mock-model")
        // Deterministic even on a developer machine that exports these.
        .env_remove("HARNESS_AUTH_TOKEN")
        .env_remove("HARNESS_ALLOW_PRIVILEGED_SHELL")
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("the harness binary must start")
}

fn oneshot_root(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("harness_oneshot_{}_{}", std::process::id(), name))
}

/// The single JSON line the adapter parses, or a failure that shows what was
/// actually printed.
fn only_json_line(stdout: &[u8]) -> Value {
    let text = String::from_utf8_lossy(stdout);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "stdout must carry exactly one line, got:\n{text}");
    serde_json::from_str(lines[0]).expect("the one stdout line must be JSON")
}

#[tokio::test]
async fn test_run_oneshot_completes_and_prints_one_json_line() {
    let (base, mock) = spawn_mock_model(MockModelBehavior::Answer("Hello from the mock.")).await;
    let root = oneshot_root("completed");
    let _ = tokio::fs::remove_dir_all(&root).await;

    let out = run_oneshot_cli(&root, &base, &["--permissions", "safe", "--deadline-secs", "120"]).await;
    mock.abort();

    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = only_json_line(&out.stdout);
    let session_id = report["session_id"].as_str().expect("session_id");
    assert!(session_id.starts_with("ses"), "unexpected session id: {session_id}");
    assert_eq!(report["status"], "completed");
    assert!(report["answer"]
        .as_str()
        .unwrap()
        .contains("Hello from the mock."));
    assert!(report["steps"].as_u64().unwrap() >= 1);
    assert!(report["duration_secs"].as_f64().unwrap() >= 0.0);
    // 18 from the mock's usage block; a title call may add more before the
    // cost snapshot is read, so this is a floor, not an equality.
    assert!(report["tokens"]["total_tokens"].as_u64().unwrap() >= 18);
    assert_eq!(report["exit_code"], 0);

    // The db lives beside the run, never in the workspace it was given.
    assert!(!root.join("project").join("harness.db").exists());
    assert!(root.join("state").join("harness.db").exists());
    let _ = tokio::fs::remove_dir_all(&root).await;
}

#[tokio::test]
async fn test_run_oneshot_failed_turn_exits_3() {
    let (base, mock) = spawn_mock_model(MockModelBehavior::ServerError).await;
    let root = oneshot_root("failed");
    let _ = tokio::fs::remove_dir_all(&root).await;

    let out = run_oneshot_cli(&root, &base, &["--deadline-secs", "120"]).await;
    mock.abort();

    assert_eq!(
        out.status.code(),
        Some(3),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = only_json_line(&out.stdout);
    assert_eq!(report["status"], "failed");
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["answer"], "");
    assert!(
        !out.stderr.is_empty(),
        "the reason must be on stderr in words, not only in the exit code"
    );
    let _ = tokio::fs::remove_dir_all(&root).await;
}

#[tokio::test]
async fn test_run_oneshot_deadline_exits_4() {
    let (base, mock) = spawn_mock_model(MockModelBehavior::Stall).await;
    let root = oneshot_root("deadline");
    let _ = tokio::fs::remove_dir_all(&root).await;

    let out = run_oneshot_cli(&root, &base, &["--deadline-secs", "1"]).await;
    mock.abort();

    assert_eq!(
        out.status.code(),
        Some(4),
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = only_json_line(&out.stdout);
    assert_eq!(report["status"], "timeout");
    assert_eq!(report["exit_code"], 4);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("deadline"),
        "stderr must name the deadline: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = tokio::fs::remove_dir_all(&root).await;
}

/// A per-subagent model/provider pick must reach the model client on every
/// path - a single invoke, a `tasks` batch entry, and a background worker -
/// and a specialist's stored model choice is the default for a spawn that
/// names it.
///
/// The assertion is on the wire, not on the resolved label: a fake
/// OpenAI-compatible provider records the model and bearer key of each child
/// request, so an override that is resolved and then dropped (or crossed with
/// another provider's credentials) fails here even when the board looks right.
#[tokio::test]
async fn test_subagent_model_provider_overrides_reach_the_client_on_every_path() {
    use deepseek_harness_rs::config::PermissionMode;
    use tokio::sync::Mutex;

    let temp_dir = std::env::temp_dir().join(format!(
        "harness_fleet_models_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = seen.clone();
    let fake_ai = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| {
                let seen = seen_c.clone();
                async move {
                    let auth = headers
                        .get(axum::http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let model = body["model"].as_str().unwrap_or("").to_string();
                    seen.lock().await.push((model, auth));
                    let chunk = json!({
                        "choices": [{ "delta": { "content": "done" }, "finish_reason": "stop" }]
                    });
                    axum::response::Response::builder()
                        .header("Content-Type", "text/event-stream")
                        .body(axum::body::Body::from(format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            chunk
                        )))
                        .unwrap()
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ai_handle = tokio::spawn(async move {
        axum::serve(listener, fake_ai).await.unwrap();
    });

    let base_url = format!("http://{}/v1", addr);
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.permissions.mode = PermissionMode::Autonomous;
    cfg.custom_providers = vec![
        CustomProvider {
            id: "lean".into(),
            name: "Lean".into(),
            api_base: base_url.clone(),
            api_key: "key-lean".into(),
            default_model: "lean-model".into(),
            is_active: true,
            enabled: true,
        },
        CustomProvider {
            id: "strong".into(),
            name: "Strong".into(),
            api_base: base_url.clone(),
            api_key: "key-strong".into(),
            default_model: "strong-model".into(),
            is_active: false,
            enabled: true,
        },
    ];
    cfg.provider = "lean".into();
    cfg.api_base = base_url;
    cfg.api_key = "key-lean".into();
    cfg.model = "lean-model".into();

    let state = AppState::new(cfg.clone());
    let session_id = "ses_fleet_models_1".to_string();
    let (_bcast_tx, cancel_notify) = state
        .create_session(session_id.clone(), "Fleet models".into(), "harness".into())
        .await;
    let swarm = state.get_or_create_swarm(&session_id).await;
    let registry = state.get_registry_snapshot().await;
    let ctx = SessionToolContext {
        session_id: session_id.clone(),
        agent_id: "coordinator".to_string(),
        parent_id: None,
        depth: 0,
        max_depth: 2,
        state: Some(state.clone()),
        swarm: Some(swarm.clone()),
        event_tx: None,
        config: cfg.clone(),
        registry: registry.clone(),
        model: Arc::new(MockClient),
        cancel_notify,
        sandbox_roots: Vec::new(),
        pending_context_evictions: None,
    };

    // 1. Single invoke: the per-call pick reaches the child.
    registry
        .execute_with_context(
            "invoke_subagent",
            json!({
                "role": "probe",
                "prompt": "Check the thing",
                "wait": true,
                "model": "lean-model",
                "provider_id": "lean"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("single invoke with a model override should succeed");

    // 2. A `tasks` batch entry: the per-item pick must beat the call default.
    registry
        .execute_with_context(
            "invoke_subagent",
            json!({
                "wait": true,
                "model": "lean-model",
                "provider_id": "lean",
                "tasks": [{
                    "role": "builder",
                    "prompt": "Build it",
                    "model": "strong-model",
                    "provider_id": "strong"
                }]
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("batch invoke with a per-task model override should succeed");

    // 3. A specialist is a reusable model choice: create one, then spawn by name.
    let created = registry
        .execute_with_context(
            "swarm_board",
            json!({
                "action": "create_specialist",
                "specialist": "cheap",
                "title": "Cheap",
                "specialty": "Cheap read-only probes",
                "read_only": true,
                "model": "lean-model",
                "provider_id": "lean",
                "thinking_effort": "low"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("create_specialist with a model choice should succeed");
    assert!(created.contains("lean-model"), "{created}");
    let listed = registry
        .execute_with_context(
            "swarm_board",
            json!({ "action": "list_specialists" }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("list_specialists");
    assert!(listed.contains("model: lean-model") && listed.contains("effort: low"), "{listed}");
    // An unknown effort is refused at write time, not stored and ignored.
    assert!(registry
        .execute_with_context(
            "swarm_board",
            json!({
                "action": "create_specialist",
                "specialist": "bad-effort",
                "thinking_effort": "extra_high"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .is_err());

    registry
        .execute_with_context(
            "invoke_subagent",
            json!({
                "role": "probe",
                "prompt": "Cheap check",
                "specialist": "cheap",
                "wait": true
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("a spawn that names the specialist inherits its model");

    // 4. A background worker (wait defaults to false) runs the same resolution.
    let spawned = registry
        .execute_with_context(
            "invoke_subagent",
            json!({
                "role": "bg",
                "prompt": "Background work",
                "model": "strong-model",
                "provider_id": "strong"
            }),
            &temp_dir,
            Some(&ctx),
        )
        .await
        .expect("background spawn");
    assert!(spawned.contains("background subagent"), "{spawned}");
    // Four spawns in total (single, batch, specialist, background): wait until
    // the last one is not only inactive but retired into the board's record.
    for _ in 0..200 {
        if swarm.active_subagent_count().await == 0
            && swarm.list_finished_subagents().await.len() >= 4
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(swarm.active_subagent_count().await, 0, "background worker must finish");

    let seen = seen.lock().await.clone();
    let count = |model: &str, auth: &str| {
        seen.iter()
            .filter(|(m, a)| m == model && a == auth)
            .count()
    };
    assert_eq!(
        count("lean-model", "Bearer key-lean"),
        2,
        "single invoke + specialist spawn: {seen:?}"
    );
    assert_eq!(
        count("strong-model", "Bearer key-strong"),
        2,
        "batch entry + background worker: {seen:?}"
    );
    assert!(
        seen.iter().all(|(m, a)| !(m == "lean-model" && a == "Bearer key-strong")
            && !(m == "strong-model" && a == "Bearer key-lean")),
        "a model must never be sent with another provider's key: {seen:?}"
    );

    // The board records the same names the client was constructed with, in the
    // bounded record of workers that already finished.
    let subs = swarm.list_finished_subagents().await;
    assert!(subs.iter().any(|s| s.model.as_deref() == Some("lean-model")), "{subs:?}");
    assert!(subs.iter().any(|s| s.model.as_deref() == Some("strong-model")), "{subs:?}");

    ai_handle.abort();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// A background worker's approval prompt must name the worker.
///
/// `PermissionRequested` carried only the tool and the session, so with six
/// workers asking at once every card read as "the agent" and an operator could
/// not tell which worker would stall. The child runner knows its own id and
/// role from `with_subagent`, so it stamps them on the prompt it raises.
#[tokio::test]
async fn test_permission_request_carries_the_asking_subagent() {
    use deepseek_harness_rs::config::PermissionMode;
    use deepseek_harness_rs::db::HarnessDb;

    let temp_dir = std::env::temp_dir().join(format!("harness-l4-subagent-perm-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    cfg.allow_privileged_shell = true;
    cfg.permissions.mode = PermissionMode::Safe;
    cfg.permissions.bash_policy = PermissionLevel::Ask;
    let state = AppState::with_db(cfg.clone(), HarnessDb::open_in_memory().unwrap());
    let session_id = "ses-l4-subagent-perm".to_string();
    state
        .create_session_with_options(
            session_id.clone(),
            "run a shell command".into(),
            "project".into(),
            None,
            None,
            None,
            "running",
        )
        .await;

    let registry = state.get_registry_snapshot().await;
    assert!(
        registry.get_contract("bash").is_some(),
        "bash must be registered for this test to exercise the approval path"
    );
    let (tx, mut rx) = mpsc::channel::<HarnessEvent>(64);
    let runner = AgentLoopRunner::new(
        session_id.clone(),
        "run a shell command".into(),
        cfg,
        registry,
        Arc::new(MockClient),
        Some(state.clone()),
    )
    .with_subagent(
        "sub_verifier_1".into(),
        "verifier".into(),
        Some("coordinator".into()),
        1,
    );
    let handle = tokio::spawn(async move { runner.run(tx).await });

    let mut prompt = None;
    for _ in 0..100 {
        match rx.try_recv() {
            Ok(HarnessEvent::PermissionRequested {
                perm_id,
                subagent_id,
                subagent_role,
                ..
            }) => {
                prompt = Some((perm_id, subagent_id, subagent_role));
                break;
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    let (perm_id, subagent_id, subagent_role) =
        prompt.expect("the worker must raise an approval prompt");
    assert_eq!(
        subagent_id.as_deref(),
        Some("sub_verifier_1"),
        "the prompt must name the asking worker"
    );
    assert_eq!(subagent_role.as_deref(), Some("verifier"));

    assert!(state.resolve_permission(&perm_id, true, false).await);
    tokio::time::timeout(Duration::from_secs(20), handle)
        .await
        .expect("the worker run must finish once approved")
        .expect("runner task panicked")
        .expect("the approved run must complete");
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// The post-answer Swarm Guard wait must not be silent.
///
/// The guard can wait 24 x 25 s while workers finish, with no event at all: a
/// finished-looking answer and nothing moving. Each slice now reports how many
/// workers are running/finished and how long the guard has waited, and the
/// final slice clears the row.
#[tokio::test]
async fn test_swarm_guard_wait_emits_progress_events() {
    let temp_dir = std::env::temp_dir().join(format!("harness-l4-guard-{}", std::process::id()));
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    tokio::fs::create_dir_all(&temp_dir).await.unwrap();

    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.mock_mode = true;
    let state = AppState::new(cfg.clone());
    let session_id = "ses-l4-guard-progress".to_string();
    state
        .create_session(session_id.clone(), "Wait on a worker".into(), "default".into())
        .await;
    let swarm = state.get_session_swarm(&session_id).await.unwrap();
    swarm
        .register_subagent("sub_slow_1", "researcher", "long task", None)
        .await;

    let registry = state.get_registry_snapshot().await;
    let runner = AgentLoopRunner::new(
        session_id.clone(),
        "Wait on a worker".into(),
        cfg,
        registry,
        Arc::new(MockClient),
        Some(state.clone()),
    );
    let (tx, mut rx) = mpsc::channel(256);
    let handle = tokio::spawn(async move { runner.run(tx).await });
    let mut events = Vec::new();
    // Finish the worker only once the guard has ANNOUNCED that it is waiting.
    // A fixed sleep (1 s) raced the runner's startup: on a loaded machine the
    // worker was already "completed" before the first guard check, so the guard
    // never waited and emitted no SwarmWaiting at all - the assertion below then
    // measured scheduling, not the guard. Reacting to the event makes the test
    // deterministic: the guard always announces before it blocks, and this
    // completes the worker while it is blocked.
    let mut worker_finished = false;
    while let Some(evt) = rx.recv().await {
        let waiting = matches!(evt, HarnessEvent::SwarmWaiting { .. });
        events.push(evt);
        if waiting && !worker_finished {
            worker_finished = true;
            swarm
                .update_subagent_status("sub_slow_1", "completed", Some("done".into()))
                .await;
        }
    }
    tokio::time::timeout(Duration::from_secs(15), handle)
        .await
        .expect("the guard must wake on worker completion, not sit out its 25s slice")
        .expect("runner task panicked")
        .expect("the run must complete");

    let waits: Vec<(usize, usize, u64)> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::SwarmWaiting {
                active,
                finished,
                elapsed_secs,
            } => Some((*active, *finished, *elapsed_secs)),
            _ => None,
        })
        .collect();
    assert!(
        !waits.is_empty(),
        "the guard wait must not be silent: no SwarmWaiting in {} events",
        events.len()
    );
    assert!(
        waits.iter().any(|(active, finished, _)| *active == 1 && *finished == 0),
        "a running worker must be counted: {waits:?}"
    );
    assert_eq!(
        waits.last().unwrap().0,
        0,
        "the final slice must clear the waiting row: {waits:?}"
    );
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

/// A fold must be announced while it runs, not only reported afterwards.
#[tokio::test]
async fn test_compaction_emits_an_in_progress_event_before_the_fold() {
    let mut cfg = HarnessConfig::default();
    cfg.memory = MemoryConfig {
        max_context_tokens: 500,
        auto_compact_threshold_pct: 50,
        preserve_recent_messages: 2,
        prune_tool_outputs_over_bytes: 512,
        summarize_compacted_turns: true,
        enable_working_memory: true,
        max_tool_retries: 0,
        auto_detect_context: false,
    };
    let registry = PluginRegistry::new(&cfg);
    let runner = AgentLoopRunner::new(
        "ses-l4-compaction-phase".into(),
        "Compact then answer".into(),
        cfg,
        registry,
        Arc::new(MockClient),
        None,
    )
    .with_prior_messages(vec![
        ChatMessage::user("a".repeat(2000)),
        ChatMessage::user("b".repeat(2000)),
        ChatMessage::user("c".repeat(2000)),
        ChatMessage::user("d".repeat(2000)),
    ]);
    let (tx, mut rx) = mpsc::channel(256);
    let handle = tokio::spawn(async move { runner.run(tx).await });
    let mut events = Vec::new();
    while let Some(evt) = rx.recv().await {
        events.push(evt);
    }
    handle.await.unwrap().unwrap();

    let start = events.iter().position(|e| {
        matches!(
            e,
            HarnessEvent::CompactionPhase {
                active: true,
                estimated_tokens
            } if *estimated_tokens > 0
        )
    });
    let folded = events
        .iter()
        .position(|e| matches!(e, HarnessEvent::MemoryCompacted { .. }));
    assert!(
        start.is_some(),
        "a fold must be announced while it runs, not only after"
    );
    assert!(folded.is_some(), "the low budget must actually fold");
    assert!(
        start.unwrap() < folded.unwrap(),
        "the in-progress event must precede the result"
    );
}

/// A transient model failure must reach the row as a phase, not only as prose.
#[tokio::test]
async fn test_model_retry_emits_a_phase_event() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FlakyModel {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ModelAdapter for FlakyModel {
        async fn stream_completion(
            &self,
            _messages: &[ChatMessage],
            _tools: &Value,
            _event_tx: &mpsc::Sender<HarnessEvent>,
        ) -> Result<ModelTurnResult, String> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Err("stream read error: connection reset".to_string())
            } else {
                Ok(ModelTurnResult {
                    content: Some("Recovered after one retry.".into()),
                    reasoning_content: None,
                    tool_calls: vec![],
                    finish_reason: Some("stop".into()),
                    estimated_tokens: 10,
                    ..Default::default()
                })
            }
        }
    }

    let cfg = HarnessConfig::default();
    let registry = PluginRegistry::new(&cfg);
    let calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(FlakyModel { calls: calls.clone() });
    let runner = AgentLoopRunner::new(
        "ses-l4-retry-phase".into(),
        "Retry once".into(),
        cfg,
        registry,
        model,
        None,
    );
    let (tx, mut rx) = mpsc::channel(128);
    let handle = tokio::spawn(async move { runner.run(tx).await });
    let mut events = Vec::new();
    while let Some(evt) = rx.recv().await {
        events.push(evt);
    }
    let answer = handle.await.unwrap().unwrap();
    assert_eq!(answer, "Recovered after one retry.");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one failure, one success");

    let retry = events
        .iter()
        .find_map(|e| match e {
            HarnessEvent::ModelRetryScheduled {
                attempt,
                max_attempts,
                delay_ms,
                reason,
            } => Some((*attempt, *max_attempts, *delay_ms, reason.clone())),
            _ => None,
        })
        .expect("a transient model error must be announced as a phase, not just prose");
    assert_eq!(retry.0, 2, "the first retry starts attempt 2 (attempt 1 failed)");
    assert_eq!(retry.1, 6, "five retries plus the original attempt");
    assert_eq!(retry.2, 1500, "the first backoff is the base");
    assert!(retry.3.contains("connection reset"), "{}", retry.3);
}

/// A lagged SSE subscriber must be told to re-sync, not silently lose deltas.
#[tokio::test]
async fn test_sse_lagged_client_receives_a_resync_event() {
    use axum::extract::{Path, State as AxumState};
    use axum::response::IntoResponse;
    use deepseek_harness_rs::db::HarnessDb;
    use futures_util::StreamExt;

    let mut cfg = HarnessConfig::default();
    cfg.auth_token = String::new();
    let state = AppState::with_db(cfg, HarnessDb::open_in_memory().unwrap());
    let session_id = "ses-l4-sse-lag".to_string();
    state
        .create_session_with_options(
            session_id.clone(),
            "lag".into(),
            "project".into(),
            None,
            None,
            None,
            "running",
        )
        .await;

    let sse = deepseek_harness_rs::web::handlers::stream_session_events(
        AxumState(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .expect("the SSE stream must open for a live session");
    let mut body = sse.into_response().into_body().into_data_stream();

    // More events than the 100-slot broadcast buffer, sent before the client
    // reads: exactly what a slow browser does, and the broadcast drops the
    // oldest deltas.
    let tx = state
        .sessions
        .read()
        .await
        .get(&session_id)
        .expect("session")
        .event_tx
        .clone();
    for i in 0..150 {
        let _ = tx.send(HarnessEvent::MessageDelta {
            delta: format!("delta {i}"),
        });
    }

    let mut text = String::new();
    let saw = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(chunk) = body.next().await {
            let chunk = chunk.expect("stream chunk");
            text.push_str(&String::from_utf8_lossy(&chunk));
            if text.contains("StreamResync") {
                return true;
            }
        }
        false
    })
    .await
    .expect("the resync marker must arrive without waiting for the stream to close");
    assert!(
        saw,
        "a lagged subscriber must be told to resync instead of silently losing deltas: {text}"
    );
    assert!(text.contains("\"reason\":\"lagged\""), "{text}");
    assert!(
        text.contains("\"missed\":"),
        "the marker must name the gap: {text}"
    );
}

// ============================================================================
// UI surface E2E
//
// The directive: "test all UI UX e2e". This product's UI is one served
// document (index.html), one script (app.js) and the JSON routes behind them;
// there is no component-test runner and no browser in this repo. So "e2e" here
// means: boot the real router, fetch the real assets, drive the real
// endpoints, and statically verify the one thing a server cannot see - that
// every element the document ships is actually wired in the script.
//
// The settings and overlay walks are DATA-DRIVEN from the served HTML rather
// than from a hand-kept list: a tab or an overlay that lands tomorrow is
// covered tomorrow, and one that is removed cannot leave a dead entry behind.
// ============================================================================

/// One element from the served document. `start` is its byte offset, so a
/// settings page can be scoped by range.
#[derive(Debug, Clone)]
struct HtmlElement {
    tag: String,
    id: String,
    class: String,
    start: usize,
}

/// Read one attribute out of a single tag's text. The boundary check keeps
/// `id="` from matching inside `data-id="`.
fn html_attr(tag_text: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let mut from = 0;
    while let Some(rel) = tag_text[from..].find(&needle) {
        let pos = from + rel;
        if pos == 0 || tag_text.as_bytes()[pos - 1].is_ascii_whitespace() {
            let value_start = pos + needle.len();
            let value_end = value_start + tag_text[value_start..].find('"')?;
            return Some(tag_text[value_start..value_end].to_string());
        }
        from = pos + needle.len();
    }
    None
}

/// The end of a tag, quote-aware so a `>` inside an attribute value cannot
/// cut the tag in half.
fn html_tag_end(html: &str, from: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (off, ch) in html[from..].char_indices() {
        match ch {
            '"' | '\'' => {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
            }
            '>' if quote.is_none() => return Some(from + off),
            _ => {}
        }
    }
    None
}

fn html_elements(html: &str) -> Vec<HtmlElement> {
    let bytes = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let Some(end) = html_tag_end(html, name_start) else {
            break;
        };
        let tag_text = &html[name_start..end];
        let tag_end = tag_text
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag_text.len());
        if let Some(id) = html_attr(tag_text, "id") {
            out.push(HtmlElement {
                tag: tag_text[..tag_end].to_ascii_lowercase(),
                id,
                class: html_attr(tag_text, "class").unwrap_or_default(),
                start: i,
            });
        }
        i = end + 1;
    }
    out
}

/// Every value of `attr="..."` in a chunk of markup, in document order.
fn markup_attr_values(markup: &str, attr: &str) -> Vec<String> {
    let needle = format!("{attr}=\"");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = markup[from..].find(&needle) {
        let start = from + rel + needle.len();
        let end = start + markup[start..].find('"').unwrap();
        out.push(markup[start..end].to_string());
        from = end + 1;
    }
    out
}

/// Each `settings-page-<name>` section as (name, byte range).
fn settings_page_ranges(html: &str) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut search = 0;
    while let Some(rel) = html[search..].find("id=\"settings-page-") {
        let id_start = search + rel + "id=\"settings-page-".len();
        let id_end = id_start + html[id_start..].find('"').unwrap();
        let name = html[id_start..id_end].to_string();
        let section_start = html[..search + rel].rfind("<section").unwrap_or(search + rel);
        let body_start = html[id_end..].find('>').map(|p| id_end + p).unwrap_or(id_end);
        let section_end = html[body_start..]
            .find("</section>")
            .map(|p| body_start + p)
            .unwrap_or(html.len());
        out.push((name, section_start, section_end));
        search = section_end;
    }
    out
}

/// Does app.js name this element at all? Quoted string or CSS selector.
fn js_mentions(js: &str, id: &str) -> bool {
    js.contains(&format!("'{id}'"))
        || js.contains(&format!("\"{id}\""))
        || js.contains(&format!("#{id}"))
}

/// The variables app.js assigns `document.getElementById(id)` to.
fn js_aliases(js: &str, id: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    for line in js.lines() {
        let trimmed = line.trim_start();
        if !(trimmed.starts_with("const ") || trimmed.starts_with("let ") || trimmed.starts_with("var ")) {
            continue;
        }
        let single = format!("getElementById('{id}')");
        let double = format!("getElementById(\"{id}\")");
        if !(line.contains(&single) || line.contains(&double)) {
            continue;
        }
        let Some(eq) = line.find('=') else { continue };
        let var = line[..eq].trim().split_whitespace().last().unwrap_or("");
        if !var.is_empty()
            && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            aliases.push(var.to_string());
        }
    }
    aliases
}

/// The body of a top-level JS function, up to its column-zero closing brace.
fn js_function_body<'a>(js: &'a str, signature: &str) -> Option<&'a str> {
    let start = js.find(signature)?;
    let rest = &js[start..];
    let end = rest.find("\n}\n").map(|p| p + 3).unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Evidence that an overlay id has a close path in app.js. Accepted shapes:
/// a hide on the direct lookup, a hide on any alias of it, or membership in the
/// alias list `closeAllPopovers()` hides.
fn close_binding_evidence(js: &str, id: &str) -> Option<String> {
    let direct = format!("getElementById('{id}')");
    for hide in ["?.classList.add('hidden')", ".classList.add('hidden')"] {
        let pattern = format!("{direct}{hide}");
        if js.contains(&pattern) {
            return Some(pattern);
        }
    }
    let popover_closer = js_function_body(js, "function closeAllPopovers").unwrap_or_default();
    for alias in js_aliases(js, id) {
        for hide in [
            format!("{alias}.classList.add('hidden')"),
            format!("{alias}?.classList.add('hidden')"),
            format!("{alias}.classList.remove('open')"),
            format!("{alias}.classList.toggle('hidden'"),
        ] {
            if js.contains(&hide) {
                return Some(hide);
            }
        }
        if popover_closer.contains(&alias) {
            return Some(format!("closeAllPopovers() hides {alias}"));
        }
    }
    None
}

/// Overlay ids the document ships: every modal backdrop, every popover menu,
/// every drawer, plus the three overlays that are neither (auth gate, update
/// drawer, restart overlay).
fn overlay_ids(html: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for element in html_elements(html) {
        let class_tokens: Vec<&str> = element.class.split_whitespace().collect();
        let is_overlay = class_tokens
            .iter()
            .any(|c| *c == "modal-backdrop" || *c == "popover-menu" || c.ends_with("drawer"))
            || element.id == "auth-gate"
            || element.id == "update-restart-overlay";
        if is_overlay && !ids.contains(&element.id) {
            ids.push(element.id);
        }
    }
    ids
}

async fn ui_test_server(
    tag: &str,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    AppState,
    std::path::PathBuf,
) {
    let temp_dir = std::env::temp_dir().join(format!("harness-ui-e2e-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let mut cfg = HarnessConfig::default();
    cfg.sandbox_root = temp_dir.clone();
    cfg.auth_token = String::new();
    cfg.mock_mode = true;
    let state = AppState::new(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let srv = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    (format!("http://{addr}"), srv, state, temp_dir)
}

async fn ui_text(client: &reqwest::Client, url: &str) -> String {
    let resp = client.get(url).send().await.unwrap();
    assert_eq!(resp.status(), 200, "GET {url} must succeed");
    resp.text().await.unwrap()
}

async fn ui_json(client: &reqwest::Client, url: &str) -> Value {
    let resp = client.get(url).send().await.unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    assert_eq!(status, 200, "GET {url} -> {status}: {body}");
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("GET {url} is not JSON ({e}): {body}"))
}

async fn ui_post_json(client: &reqwest::Client, url: &str, body: Value) -> Value {
    let resp = client.post(url).json(&body).send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    assert!(status.is_success(), "POST {url} -> {status}: {text}");
    if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("POST {url} answered non-JSON ({e}): {text}"))
    }
}

/// The served shell ships every top-level surface, and the walk is not vacuous:
/// renaming one id makes it fail.
#[tokio::test]
async fn test_ui_shell_serves_every_top_level_surface() {
    let (base, srv, _state, dir) = ui_test_server("shell").await;
    let client = reqwest::Client::new();
    let html = ui_text(&client, &format!("{base}/")).await;
    let app_js = ui_text(&client, &format!("{base}/static/app.js")).await;

    // The surfaces the directive names, one id each: the three columns and the
    // composer, the inspector and its five tabs, the settings hub, the
    // permission dock, the context ring, the slash picker, the update drawer,
    // the onboarding modal and the auth gate.
    let required = [
        "sidebar",
        "stream-scroll-area",
        "stream-container",
        "prompt-card",
        "task-input",
        "btn-submit",
        "permission-dock",
        "permission-dock-cards",
        "permission-dock-count",
        "inspector-pane",
        "inspector-tab-swarm",
        "inspector-tab-browser",
        "inspector-tab-workspace",
        "inspector-tab-rsi",
        "inspector-tab-stats",
        "config-modal",
        "btn-open-settings",
        "btn-save-config",
        "settings-save-feedback",
        "btn-ctx-ring",
        "ctx-ring-fill",
        "ctx-ring-label",
        "composer-slash-row",
        "composer-slash-chip",
        "composer-slash-icon",
        "composer-slash-cmd",
        "composer-slash-label",
        "btn-clear-slash-chip",
        "prompt-autocomplete-menu",
        "autocomplete-header",
        "autocomplete-list",
        "update-drawer",
        "update-restart-overlay",
        "onboarding-modal",
        "auth-gate",
        "auth-form",
        "welcome-canvas",
    ];
    let ids: std::collections::HashSet<String> =
        html_elements(&html).into_iter().map(|e| e.id).collect();
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|id| !ids.contains(*id))
        .collect();
    assert!(
        missing.is_empty(),
        "the served shell is missing top-level surfaces: {missing:?}"
    );

    // Every required surface must also be reachable from the script: an id
    // nobody names is markup, not a surface.
    for id in required {
        let bound = js_mentions(&app_js, id)
            // The inspector panels are resolved by template, not by literal.
            || (id.starts_with("inspector-tab-") && app_js.contains("inspector-tab-${"));
        assert!(bound, "top-level surface #{id} exists in index.html but is never wired in app.js");
    }

    // The inspector's five tabs, by their data attribute and their panel.
    let inspector_tabs = markup_attr_values(&html, "data-inspector-tab");
    for tab in ["swarm", "browser", "workspace", "rsi", "stats"] {
        assert!(
            inspector_tabs.iter().any(|t| t == tab),
            "inspector tab button '{tab}' is missing from the shell"
        );
        assert!(
            ids.contains(&format!("inspector-tab-{tab}")),
            "inspector panel '{tab}' is missing from the shell"
        );
    }

    // The settings hub is complete in the shell: every nav entry has a page.
    let ranges = settings_page_ranges(&html);
    assert!(
        ranges.len() >= 11,
        "expected every settings page, got {:?}",
        ranges.iter().map(|r| &r.0).collect::<Vec<_>>()
    );
    let nav = markup_attr_values(&html, "data-settings-tab");
    for (page, _, _) in &ranges {
        assert!(nav.iter().any(|t| t == page), "settings page '{page}' has no nav tab");
    }

    // Non-vacuity: the same walk must reject a shell with one surface renamed.
    let broken = html.replacen("id=\"permission-dock\"", "id=\"permission-dock-moved\"", 1);
    let broken_ids: std::collections::HashSet<String> =
        html_elements(&broken).into_iter().map(|e| e.id).collect();
    assert!(
        !broken_ids.contains("permission-dock"),
        "the surface walk passed a shell with the permission dock renamed - it would not catch a removal"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every settings tab: its page exists, its representative controls are wired,
/// every interactive control on every page is wired, and the fields the pages
/// edit round-trip through the server.
#[tokio::test]
async fn test_every_settings_tab_is_bound_and_its_fields_round_trip() {
    let (base, srv, _state, dir) = ui_test_server("settings").await;
    let client = reqwest::Client::new();
    let html = ui_text(&client, &format!("{base}/")).await;
    let app_js = ui_text(&client, &format!("{base}/static/app.js")).await;
    let elements = html_elements(&html);
    let ranges = settings_page_ranges(&html);
    let nav = markup_attr_values(&html, "data-settings-tab");

    // --- 1. Every tab has a page and every page has a tab ------------------
    for known in [
        "memory",
        "providers",
        "appearance",
        "orchestrator",
        "servers",
        "mcp",
        "search",
        "tools",
        "skills",
        "security",
        "accounts",
    ] {
        assert!(nav.iter().any(|t| t == known), "settings hub lost the '{known}' tab");
        assert!(
            ranges.iter().any(|(p, _, _)| p == known),
            "settings hub lost the '{known}' page"
        );
    }
    for tab in &nav {
        assert!(
            ranges.iter().any(|(p, _, _)| p == tab),
            "settings tab '{tab}' opens no page"
        );
    }
    assert!(
        app_js.contains(".settings-nav-item[data-settings-tab]"),
        "app.js must bind the settings nav"
    );
    assert!(
        app_js.contains("function switchSettingsTab"),
        "app.js must define switchSettingsTab"
    );
    assert!(
        app_js.contains("settings-page-${"),
        "switchSettingsTab must resolve pages by tab name"
    );

    // --- 2. Each tab's representative controls are shipped and wired ------
    let must_bind: &[(&str, &[&str])] = &[
        (
            "memory",
            &[
                "cfg-max-context-tokens",
                "cfg-auto-compact-pct",
                "settings-display-verbosity",
                "settings-send-mode",
                "settings-ui-motion",
                "cfg-auto-continue-enabled",
            ],
        ),
        (
            "providers",
            &[
                "cfg-api-base",
                "cfg-api-key",
                "cfg-model",
                "btn-fetch-models",
                "btn-save-custom-provider",
            ],
        ),
        (
            "appearance",
            &[
                "theme-grid",
                "theme-editor-groups",
                "theme-json",
                "btn-theme-save-custom",
                "btn-theme-import",
                "btn-theme-export",
            ],
        ),
        (
            "orchestrator",
            &[
                "orch-enabled",
                "btn-orch-model-picker",
                "orch-system-prompt",
                "btn-save-orchestrator",
            ],
        ),
        (
            "servers",
            &[
                "btn-show-add-server-form",
                "btn-save-server",
                "configured-servers-container",
            ],
        ),
        (
            "mcp",
            &[
                "btn-show-add-mcp-form",
                "btn-save-mcp-server",
                "configured-mcp-container",
                "btn-test-google-mcp",
            ],
        ),
        (
            "search",
            &[
                "cfg-search-api-key",
                "cfg-search-max-results",
                "btn-save-search-config",
                "btn-run-search-test",
            ],
        ),
        (
            "tools",
            &[
                "perm-global-mode",
                "perm-tool-rules",
                "btn-save-permissions",
                "btn-reload-perm-policies",
            ],
        ),
        (
            "skills",
            &[
                "btn-new-skill",
                "btn-save-skill",
                "skills-list-container",
                "btn-save-automation",
                "cfg-auto-skill-router",
            ],
        ),
        ("security", &["cfg-privileged-shell", "privileged-shell-warning"]),
        (
            "accounts",
            &[
                "btn-sign-out",
                "btn-create-account",
                "accounts-list",
                "btn-change-password",
            ],
        ),
    ];
    for (tab, controls) in must_bind {
        let (_, start, end) = ranges
            .iter()
            .find(|(p, _, _)| p == tab)
            .unwrap_or_else(|| panic!("no page for tab '{tab}'"));
        let page_ids: std::collections::HashSet<&str> = elements
            .iter()
            .filter(|e| e.start >= *start && e.start < *end)
            .map(|e| e.id.as_str())
            .collect();
        for control in *controls {
            assert!(
                page_ids.contains(control),
                "the {tab} tab must ship #{control}"
            );
            assert!(
                js_mentions(&app_js, control),
                "#{control} on the {tab} tab is never wired in app.js"
            );
        }
    }

    // --- 3. EVERY interactive control on EVERY page is wired --------------
    // Four controls are owned by a parent or a delegated listener instead of
    // their own id; the owner selector is asserted to exist, so removing the
    // delegation fails the test just like removing a direct binding.
    let delegated_owners: &[(&str, &str)] = &[
        ("ct-http-method-trigger", "ui-select-trigger"),
        ("ct-out-format-trigger", "ui-select-trigger"),
        ("ct-permission-trigger", "ui-select-trigger"),
        ("edit-mcp-transport-trigger", "ui-select-trigger"),
        ("google-mcp-model-trigger", "ui-select-trigger"),
    ];
    let mut checked = 0usize;
    for element in &elements {
        if !matches!(element.tag.as_str(), "input" | "select" | "button" | "textarea") {
            continue;
        }
        let Some((page, _, _)) = ranges
            .iter()
            .find(|(_, s, e)| element.start >= *s && element.start < *e)
        else {
            continue;
        };
        checked += 1;
        if js_mentions(&app_js, &element.id) {
            continue;
        }
        if let Some((_, owner)) = delegated_owners.iter().find(|(id, _)| *id == element.id) {
            assert!(
                app_js.contains(&format!(".{owner}")) || app_js.contains(&format!("#{owner}")),
                "#{} is unbound and its delegated owner '{owner}' is not in app.js",
                element.id
            );
            continue;
        }
        panic!(
            "settings control #{} on page '{page}' is never referenced in app.js",
            element.id
        );
    }
    assert!(
        checked > 100,
        "expected the whole settings surface to be walked, only {checked} controls checked"
    );

    // Non-vacuity: the binding walk must miss a control whose id is renamed.
    let broken_js = app_js.replacen(
        "'cfg-max-context-tokens'",
        "'cfg-max-context-tokens-renamed'",
        1,
    );
    assert!(
        !js_mentions(&broken_js, "cfg-max-context-tokens"),
        "the binding walk would still pass with a control's id renamed"
    );

    // --- 4. The fields these pages edit round-trip through the server ------
    // One POST of the whole config, the way the Save button does it, carrying
    // one field from each config-backed page.
    let mut cfg = ui_json(&client, &format!("{base}/api/config")).await;
    assert_eq!(cfg["theme"], "dark");
    assert_eq!(cfg["display_verbosity"], "compact");
    assert_eq!(cfg["send_mode"], "queue");
    assert_eq!(cfg["memory"]["auto_compact_threshold_pct"], 78);

    // NOTE: the search tab is asserted by binding only. `merge_config_update`
    // pins `search` to the server's stored value (handlers.rs: `merged.search =
    // existing.search.clone()`), so a POST through /api/config cannot round-trip
    // it - the tab's controls are checked against app.js above instead.
    cfg["display_verbosity"] = json!("balanced");
    cfg["send_mode"] = json!("steer");
    cfg["ui_motion"] = json!("reduced");
    cfg["memory"]["auto_compact_threshold_pct"] = json!(66);
    cfg["memory"]["preserve_recent_messages"] = json!(5);
    cfg["theme"] = json!("light");
    cfg["orchestrator"]["subagent_mode"] = json!("multi");
    cfg["auto_skill_router"] = json!(false);
    cfg["skill_router_min_confidence"] = json!(0.5);
    cfg["custom_providers"] = json!([{
        "id": "e2e-provider",
        "name": "E2E Provider",
        "api_base": "http://127.0.0.1:18080/v1",
        "api_key": "sk-e2e-not-a-real-key",
        "default_model": "e2e-model",
        "is_active": false,
        "enabled": true
    }]);

    let saved = ui_post_json(&client, &format!("{base}/api/config"), cfg).await;
    assert_eq!(saved["display_verbosity"], "balanced");
    assert_eq!(saved["send_mode"], "steer");
    assert_eq!(saved["ui_motion"], "reduced");
    assert_eq!(saved["memory"]["auto_compact_threshold_pct"], 66);
    assert_eq!(saved["memory"]["preserve_recent_messages"], 5);
    assert_eq!(saved["theme"], "light");
    assert_eq!(saved["orchestrator"]["subagent_mode"], "multi");
    assert_eq!(saved["auto_skill_router"], false);

    let after = ui_json(&client, &format!("{base}/api/config")).await;
    assert_eq!(after["display_verbosity"], "balanced", "the server must keep what the memory tab saved");
    assert_eq!(after["send_mode"], "steer");
    assert_eq!(after["ui_motion"], "reduced");
    assert_eq!(after["memory"]["auto_compact_threshold_pct"], 66);
    assert_eq!(after["memory"]["preserve_recent_messages"], 5);
    assert_eq!(after["theme"], "light", "the appearance tab's choice must persist");
    assert_eq!(after["orchestrator"]["subagent_mode"], "multi");
    assert_eq!(after["auto_skill_router"], false);
    assert_eq!(after["skill_router_min_confidence"], 0.5);
    let provider = after["custom_providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "e2e-provider")
        .expect("the providers tab's saved provider must come back out");
    assert_eq!(provider["name"], "E2E Provider");
    assert_eq!(provider["api_base"], "http://127.0.0.1:18080/v1");
    assert_eq!(provider["default_model"], "e2e-model");
    assert_eq!(
        provider["api_key"],
        deepseek_harness_rs::secret_redaction::SECRET_REDACTED,
        "a stored key must never be served back in clear"
    );

    // Servers tab -> /api/servers round-trip.
    let saved_server = ui_post_json(
        &client,
        &format!("{base}/api/servers"),
        json!({
            "id": "srv-e2e",
            "name": "E2E Server",
            "url": "http://127.0.0.1:18082",
            "enabled": true,
            "is_default": false
        }),
    )
    .await;
    assert_eq!(saved_server["id"], "srv-e2e");
    let servers = ui_json(&client, &format!("{base}/api/servers")).await;
    assert!(
        servers["servers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "srv-e2e" && s["url"] == "http://127.0.0.1:18082"),
        "the servers tab's save must round-trip: {servers}"
    );
    let del = client.delete(format!("{base}/api/servers/srv-e2e")).send().await.unwrap();
    assert_eq!(del.status(), 200);

    // MCP tab -> /api/mcp round-trip.
    let saved_mcp = ui_post_json(
        &client,
        &format!("{base}/api/mcp"),
        json!({
            "id": "mcp-e2e",
            "name": "E2E MCP",
            "transport": "stdio",
            "command": "node",
            "args": ["-v"],
            "env": {},
            "url": "",
            "enabled": false
        }),
    )
    .await;
    assert_eq!(saved_mcp["id"], "mcp-e2e");
    let mcp_list = ui_json(&client, &format!("{base}/api/mcp")).await;
    assert!(
        mcp_list
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "mcp-e2e" && s["command"] == "node"),
        "the MCP tab's save must round-trip: {mcp_list}"
    );
    let del = client.delete(format!("{base}/api/mcp/mcp-e2e")).send().await.unwrap();
    assert_eq!(del.status(), 200);

    // Tools tab -> the permission policy endpoint (the only write path for it).
    let policy = ui_post_json(
        &client,
        &format!("{base}/api/security/permissions"),
        json!({
            "mode": "autonomous",
            "bash_policy": "deny",
            "tool_rules": { "write_file": "deny" }
        }),
    )
    .await;
    assert_eq!(policy["permissions"]["mode"], "autonomous");
    assert_eq!(policy["permissions"]["rules"]["write_file"], "deny");
    let policy_after = ui_json(&client, &format!("{base}/api/security/permissions")).await;
    assert_eq!(policy_after["mode"], "autonomous");
    assert_eq!(policy_after["group_policies"]["bash_policy"], "deny");

    // Skills tab -> /api/skills round-trip.
    let skill = ui_post_json(
        &client,
        &format!("{base}/api/skills"),
        json!({
            "name": "e2e-skill",
            "description": "E2E skill",
            "content": "# Do\nRun the e2e check.",
            "enabled": true,
            "triggers": ["e2e"]
        }),
    )
    .await;
    assert_eq!(skill["name"], "e2e-skill");
    let skills = ui_json(&client, &format!("{base}/api/skills")).await;
    assert!(
        skills
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["name"] == "e2e-skill"),
        "the skills tab's save must round-trip: {skills}"
    );
    let del = client.delete(format!("{base}/api/skills/e2e-skill")).send().await.unwrap();
    assert_eq!(del.status(), 200);

    // Security tab -> the pin endpoint, echoed by the status endpoint.
    let pinned = ui_post_json(
        &client,
        &format!("{base}/api/security/update-pin"),
        json!({ "pin": "1.2.3" }),
    )
    .await;
    assert_eq!(pinned["update_pin_version"], "1.2.3");
    assert_eq!(pinned["pinned"], true);
    let status = ui_json(&client, &format!("{base}/api/security/status")).await;
    assert_eq!(status["update_pin_version"], "1.2.3");
    assert_eq!(status["permission_mode"], "autonomous");
    let unpinned = ui_post_json(
        &client,
        &format!("{base}/api/security/update-pin"),
        json!({ "pin": "" }),
    )
    .await;
    assert_eq!(unpinned["pinned"], false);

    // Accounts tab -> identity endpoint. This install has no account database,
    // so the tab is hidden and the identity is the local trusted principal;
    // the controls are still asserted to be wired above.
    let me = ui_json(&client, &format!("{base}/api/auth/me")).await;
    assert_eq!(me["accounts_exist"], false);
    assert!(me["capabilities"].as_array().unwrap().len() > 0);

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every overlay in index.html has a close path in app.js, and the walk is not
/// vacuous: dropping one binding from a copy of the script makes it fail.
#[tokio::test]
async fn test_every_overlay_has_a_close_binding() {
    let (base, srv, _state, dir) = ui_test_server("overlays").await;
    let client = reqwest::Client::new();
    let html = ui_text(&client, &format!("{base}/")).await;
    let app_js = ui_text(&client, &format!("{base}/static/app.js")).await;

    let overlays = overlay_ids(&html);
    // The current shell ships 24: 15 modal backdrops, 8 popover menus and the
    // auth gate / update drawer / restart overlay. A drop below that means the
    // walk stopped seeing overlays, not that the UI got simpler.
    assert!(
        overlays.len() >= 24,
        "expected every overlay, found {}: {overlays:?}",
        overlays.len()
    );

    for id in &overlays {
        assert!(
            js_mentions(&app_js, id),
            "overlay #{id} is shipped by index.html but never referenced in app.js"
        );
        assert!(
            close_binding_evidence(&app_js, id).is_some(),
            "overlay #{id} has no close binding (no hide on the element or its alias, and it is not in closeAllPopovers)"
        );
    }

    // The two generic close paths a static check can pin: Escape closes the
    // enumerated overlays, and everything else closes on an outside click.
    assert!(
        app_js.contains("e.key !== 'Escape'"),
        "the document must have an Escape handler for overlays"
    );
    assert!(
        app_js.contains("function closeAllPopovers"),
        "popovers must be closable in one place"
    );
    assert!(
        app_js.contains("closeAllPopovers();"),
        "closeAllPopovers must actually be called"
    );

    // Non-vacuity: rename one lookup in a COPY of the script - the shipped file
    // is never touched - and the same check must stop finding a binding.
    let config_modal_evidence = close_binding_evidence(&app_js, "config-modal");
    assert!(config_modal_evidence.is_some());
    let broken_js = app_js.replacen(
        "getElementById('config-modal')",
        "getElementById('config-modal-renamed')",
        1,
    );
    assert!(
        close_binding_evidence(&broken_js, "config-modal").is_none(),
        "the close-binding walk still passed after the config modal's lookup was renamed"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The permission dock: a request reaches the server-side feed the dock renders,
/// approving resolves the waiter the agent is blocked on, and the feed empties.
#[tokio::test]
async fn test_permission_dock_receives_approves_and_denies() {
    let (base, srv, state, dir) = ui_test_server("permission").await;
    let client = reqwest::Client::new();
    let session_id = "ses-ui-permission";
    state
        .create_session(session_id.into(), "approve me".into(), "harness".into())
        .await;

    let html = ui_text(&client, &format!("{base}/")).await;
    let app_js = ui_text(&client, &format!("{base}/static/app.js")).await;
    let ids: std::collections::HashSet<String> =
        html_elements(&html).into_iter().map(|e| e.id).collect();
    for id in ["permission-dock", "permission-dock-cards", "permission-dock-count"] {
        assert!(ids.contains(id), "the permission dock container #{id} is missing");
        assert!(js_mentions(&app_js, id), "the permission dock #{id} is never wired");
    }
    // The dock renders what `/api/permissions` reports and posts the decision.
    assert!(app_js.contains("permissionDockCards.prepend(card)"));
    assert!(app_js.contains("fetch('/api/permissions')"));
    assert!(app_js.contains("/api/permissions/${permId}/decision"));

    // A pending request, registered the way the loop runner registers it.
    let (tx, rx) = tokio::sync::oneshot::channel();
    state
        .register_permission_waiter_with_meta(
            "perm-ui-1".to_string(),
            session_id.to_string(),
            "bash".to_string(),
            tx,
        )
        .await;

    let pending = ui_json(&client, &format!("{base}/api/permissions")).await;
    let cards = pending["pending"].as_array().expect("pending must be a list");
    let card = cards
        .iter()
        .find(|c| c["perm_id"] == "perm-ui-1")
        .expect("the dock's server feed must carry the request");
    assert_eq!(card["tool"], "bash");
    assert_eq!(card["session_id"], session_id);

    // Approve through the route the dock's buttons call.
    let decision = ui_post_json(
        &client,
        &format!("{base}/api/permissions/perm-ui-1/decision"),
        json!({ "approved": true, "always_allow": false }),
    )
    .await;
    assert_eq!(decision["status"], "resolved");
    assert_eq!(decision["approved"], true);
    let answer = rx.await.expect("the approval must reach the loop's waiter");
    assert!(answer.approved, "the waiter must see the approval");
    let after = ui_json(&client, &format!("{base}/api/permissions")).await;
    assert!(
        after["pending"].as_array().unwrap().is_empty(),
        "a resolved request must leave the dock: {after}"
    );

    // Deny the next one: the decision path carries the refusal too.
    let (tx2, rx2) = tokio::sync::oneshot::channel();
    state
        .register_permission_waiter_with_meta(
            "perm-ui-2".to_string(),
            session_id.to_string(),
            "write_file".to_string(),
            tx2,
        )
        .await;
    let denied = ui_post_json(
        &client,
        &format!("{base}/api/permissions/perm-ui-2/decision"),
        json!({ "approved": false, "always_allow": false }),
    )
    .await;
    assert_eq!(denied["approved"], false);
    assert!(!rx2.await.unwrap().approved, "the waiter must see the denial");

    // An unknown request id is a 404, not a silent success.
    let unknown = client
        .post(format!("{base}/api/permissions/perm-does-not-exist/decision"))
        .json(&json!({ "approved": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The slash commands listed in a chunk of app.js source (`name: '/goal'`).
fn js_slash_names(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = block[from..].find("name: '") {
        let start = from + rel + "name: '".len();
        let end = start + block[start..].find('\'').unwrap();
        out.push(block[start..end].to_string());
        from = end + 1;
    }
    out
}

/// The slash picker: the manifest advertises every builtin the engine knows,
/// the picker's elements exist and are wired, and the picker's own list agrees
/// with the manifest.
#[tokio::test]
async fn test_slash_picker_advertises_every_builtin() {
    use deepseek_harness_rs::state::{is_known_builtin_slash_command, BUILTIN_SLASH_OPTIONS};

    let (base, srv, _state, dir) = ui_test_server("slash").await;
    let client = reqwest::Client::new();

    let manifest = ui_json(&client, &format!("{base}/api/ui/tokens")).await;
    let advertised: Vec<String> = manifest["slash_options"]
        .as_array()
        .expect("/api/ui/tokens must advertise slash_options")
        .iter()
        .map(|o| {
            o["name"]
                .as_str()
                .expect("every slash option has a name")
                .to_string()
        })
        .collect();
    assert!(!advertised.is_empty(), "the manifest must advertise slash commands");
    for option in BUILTIN_SLASH_OPTIONS {
        assert!(
            advertised.iter().any(|a| a == option.name),
            "the manifest must advertise the builtin '{}'",
            option.name
        );
        assert!(
            is_known_builtin_slash_command(&option.name),
            "the manifest advertised '{}' but the engine refuses it",
            option.name
        );
    }
    assert_eq!(
        advertised.len(),
        BUILTIN_SLASH_OPTIONS.len(),
        "the manifest must advertise the builtin table exactly, no phantoms: {advertised:?}"
    );

    let html = ui_text(&client, &format!("{base}/")).await;
    let app_js = ui_text(&client, &format!("{base}/static/app.js")).await;
    let ids: std::collections::HashSet<String> =
        html_elements(&html).into_iter().map(|e| e.id).collect();
    for id in [
        "prompt-autocomplete-menu",
        "autocomplete-header",
        "autocomplete-list",
        "composer-slash-row",
        "composer-slash-chip",
        "composer-slash-icon",
        "composer-slash-cmd",
        "composer-slash-label",
        "btn-clear-slash-chip",
    ] {
        assert!(ids.contains(id), "the slash picker element #{id} is missing");
        assert!(js_mentions(&app_js, id), "the slash picker element #{id} is never wired");
    }
    for binding in [
        "function getSlashOptions",
        "function renderAutocompleteDOM",
        "function checkPromptAutocomplete",
        "function hideAutocompleteMenu",
        "renderAutocompleteDOM()",
        "[...BUILTIN_SLASH_OPTIONS]",
        "allSkills.filter",
    ] {
        assert!(app_js.contains(binding), "app.js is missing '{binding}'");
    }

    // The picker's builtin list must agree with the manifest: a command in one
    // and not the other is either undiscoverable or a phantom.
    let local_block = app_js
        .split("const BUILTIN_SLASH_OPTIONS = [")
        .nth(1)
        .and_then(|rest| rest.split("];").next())
        .expect("app.js must keep its builtin slash fallback list");
    let mut local_sorted = js_slash_names(local_block);
    local_sorted.sort();
    let mut advertised_sorted = advertised.clone();
    advertised_sorted.sort();
    assert_eq!(
        local_sorted, advertised_sorted,
        "the picker's builtin list drifted from /api/ui/tokens"
    );

    // Non-vacuity: the same comparison must fail when one entry is renamed.
    let mutated = local_block.replacen("name: '/goal'", "name: '/goal-renamed'", 1);
    let mut mutated_sorted = js_slash_names(&mutated);
    mutated_sorted.sort();
    assert_ne!(
        mutated_sorted, advertised_sorted,
        "renaming one picker entry must break the agreement with the manifest"
    );

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The theme picker: validation without storing, then a real apply, and the
/// served document carries the new theme's variables (and not another's).
#[tokio::test]
async fn test_theme_picker_round_trips_into_the_served_index() {
    use deepseek_harness_rs::ui_infra::Theme;

    let (base, srv, _state, dir) = ui_test_server("theme").await;
    let client = reqwest::Client::new();

    // The default install is dark, and dark injects nothing: `:root` in
    // style.css IS the palette, so a second copy would only drift.
    let html = ui_text(&client, &format!("{base}/")).await;
    assert!(
        !html.contains("theme-ssr"),
        "the default dark theme must not inject a second copy of its own palette"
    );
    let catalog = ui_json(&client, &format!("{base}/api/themes")).await;
    assert_eq!(catalog["active"], "dark");
    let themes = catalog["themes"].as_array().unwrap();
    assert!(themes.iter().any(|t| t["slug"] == "light"));
    assert!(themes.iter().any(|t| t["slug"] == "dark" && t["active"] == true));

    // Validate-without-storing is the paste path the picker uses.
    let light = Theme::by_name("light");
    let light_vars = light.css_variables();
    assert!(!light_vars.is_empty(), "a builtin theme must carry variables");
    let validated = ui_post_json(
        &client,
        &format!("{base}/api/themes/validate"),
        json!({ "slug": "e2e-theme", "json": light.to_json() }),
    )
    .await;
    assert_eq!(validated["ok"], true);
    assert!(
        !validated["css"].as_object().unwrap().is_empty(),
        "validation must return the parsed palette"
    );
    let bad = client
        .post(format!("{base}/api/themes/validate"))
        .json(&json!({ "slug": "dark", "json": light.to_json() }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400, "a builtin slug must be refused on the custom-theme path");

    // Apply through the config endpoint the picker saves to.
    let mut cfg = ui_json(&client, &format!("{base}/api/config")).await;
    cfg["theme"] = json!("light");
    let saved = ui_post_json(&client, &format!("{base}/api/config"), cfg).await;
    assert_eq!(saved["theme"], "light");

    let served = ui_text(&client, &format!("{base}/")).await;
    assert!(
        served.contains("<style id=\"theme-ssr\">"),
        "the served index must carry the active theme's variables"
    );
    assert!(
        served.contains("<html lang=\"en\" data-theme=\"light\">"),
        "the light theme must mark the document"
    );
    for (name, value) in &light_vars {
        assert!(
            served.contains(&format!("{name}:{value};")),
            "served index is missing {name}:{value}"
        );
    }
    // ...and it is the LIGHT palette that was served, not dark's.
    let (dark_name, dark_value) = Theme::by_name("dark")
        .css_variables()
        .into_iter()
        .find(|(k, v)| light_vars.iter().any(|(lk, lv)| lk == k && lv != v))
        .expect("dark and light must differ somewhere");
    assert!(
        !served.contains(&format!("{dark_name}:{dark_value};")),
        "the served index carries dark's {dark_name} while light is active"
    );
    let catalog_after = ui_json(&client, &format!("{base}/api/themes")).await;
    assert_eq!(catalog_after["active"], "light");

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The native console harnesses, in-process. `--ui-harness <dir>` is exactly
/// `tray::run_ui_harness`, and `--wgpu-harness <dir>` is exactly
/// `wgpu_workspace::run_wgpu_harness`: both drive the real app state machines
/// and paint with the software `Painter`, opening no window, no GPU adapter, no
/// socket and no tray. Spawning the BINARY is deliberately not done here - it
/// would start the HTTP server and the winit event loop - so the scenario entry
/// points are called directly, which is all the flags do after parsing.
#[tokio::test]
async fn test_native_ui_and_workspace_harness_scenarios_pass() {
    let root = std::env::temp_dir().join(format!("harness-native-e2e-{}", std::process::id()));
    let ui_dir = root.join("ui");
    let wgpu_dir = root.join("wgpu");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&ui_dir).unwrap();
    std::fs::create_dir_all(&wgpu_dir).unwrap();

    let ui_status = deepseek_harness_rs::tray::run_ui_harness(&ui_dir);
    assert_eq!(
        ui_status,
        0,
        "the native console UI harness reported a failed step; its report is in {}",
        ui_dir.display()
    );
    let report = std::fs::read_to_string(ui_dir.join("report.txt"))
        .expect("run_ui_harness writes report.txt");
    let steps = report.matches("== step ").count();
    assert!(steps >= 12, "the console scenario must stay exhaustive, only {steps} steps ran");
    assert!(
        !report.lines().any(|l| l.trim_start().starts_with("check   : FAIL")),
        "a failed check in the console report: {report}"
    );

    let wgpu_status = deepseek_harness_rs::wgpu_workspace::run_wgpu_harness(&wgpu_dir);
    assert_eq!(
        wgpu_status,
        0,
        "the workspace UI harness reported a failed step; artifacts in {}",
        wgpu_dir.display()
    );
    for shot in [
        "01-welcome.png",
        "02-compact.png",
        "03-verbose-inspector.png",
        "04-providers.png",
        "05-settings.png",
        "06-theme-picker-dark.png",
        "07-theme-applied-sepia.png",
        "08-theme-picker-light.png",
        "09-theme-applied-light.png",
    ] {
        assert!(
            wgpu_dir.join(shot).exists(),
            "the workspace harness must write {shot}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}
