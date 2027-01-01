//! Cross-provider consultation and `sgian mcp` (docs/design/mcp-consult.md,
//! step 1): the pure pieces, the daemon path end to end against a fake Codex
//! CLI, and the MCP server against a recording backend.

use super::*;
use crate::mcp::*;
use std::cell::{Cell, RefCell};

#[test]
fn consult_paths_prompt_outcome_and_truncation_are_pure() {
    assert!(validate_consult_paths(&["src/lib.rs".into(), "docs".into()]).is_ok());
    for bad in ["", "/etc/passwd", "../other", "src/../../x", "-rf", "a\nb"] {
        assert!(
            validate_consult_paths(&[bad.to_string()]).is_err(),
            "{bad:?} must be refused"
        );
    }
    assert!(validate_consult_paths(&vec!["a".to_string(); 33]).is_err());

    let prompt = consult_prompt("  Is the lock order safe?  ", &["src/serve.rs".into()]);
    assert!(prompt.contains("independent review"));
    assert!(prompt.contains("- src/serve.rs\n"));
    assert!(prompt.ends_with("Question:\nIs the lock order safe?\n"));
    assert!(!consult_prompt("q", &[]).contains("Start with these paths"));

    // The last complete assistant message after the last user message wins;
    // an earlier turn and the reviewer's narration are not the answer.
    let events = vec![
        json!({"kind": "user_message", "text": "old"}),
        json!({"kind": "message_start"}),
        json!({"kind": "text_delta", "text": "old answer"}),
        json!({"kind": "message_complete"}),
        json!({"kind": "turn_complete", "subtype": "success"}),
        json!({"kind": "user_message", "text": "new"}),
        json!({"kind": "message_start"}),
        json!({"kind": "text_delta", "text": "Looking at the code."}),
        json!({"kind": "message_complete"}),
        json!({"kind": "tool_use", "name": "shell"}),
        json!({"kind": "message_start"}),
        json!({"kind": "text_delta", "text": "It is "}),
        json!({"kind": "text_delta", "text": "safe."}),
        json!({"kind": "message_complete"}),
    ];
    let running = consult_outcome(&events);
    assert_eq!(running.subtype, None);
    assert_eq!(running.answer.as_deref(), Some("It is safe."));
    let mut done = events.clone();
    done.push(json!({"kind": "turn_complete", "subtype": "success"}));
    assert_eq!(consult_outcome(&done).subtype.as_deref(), Some("success"));
    let failed = consult_outcome(&[
        json!({"kind": "user_message"}),
        json!({"kind": "error", "message": "not signed in"}),
        json!({"kind": "turn_complete", "subtype": "error_during_execution"}),
    ]);
    assert_eq!(failed.answer, None);
    assert_eq!(failed.error.as_deref(), Some("not signed in"));
    assert_eq!(failed.subtype.as_deref(), Some("error_during_execution"));

    // Claude Code reports a turn it could not run as a flagged success.
    let unauthenticated = consult_outcome(&[
        json!({"kind": "user_message"}),
        json!({"kind": "turn_complete", "subtype": "success", "is_error": true,
               "result": "Failed to authenticate"}),
    ]);
    assert_eq!(
        unauthenticated.subtype.as_deref(),
        Some("error_during_execution")
    );
    assert_eq!(unauthenticated.answer, None);
    assert_eq!(
        unauthenticated.error.as_deref(),
        Some("Failed to authenticate")
    );
    // An answer that was not streamed is taken from the result.
    let unstreamed = consult_outcome(&[
        json!({"kind": "user_message"}),
        json!({"kind": "turn_complete", "subtype": "success", "is_error": false,
               "result": "It is safe."}),
    ]);
    assert_eq!(unstreamed.answer.as_deref(), Some("It is safe."));

    assert_eq!(truncate_answer("short", 64), ("short".to_string(), false));
    // "é" is two bytes: a cut inside it backs up to the boundary.
    assert_eq!(truncate_answer("aé", 2), ("a".to_string(), true));

    // Codex is held by its sandbox, Claude Code by the tools it is offered;
    // the other two have no reviewer.
    assert_eq!(
        consult_reviewer_enforcement(AgentBackendKind::Codex),
        Ok("sandboxed")
    );
    assert_eq!(
        consult_reviewer_enforcement(AgentBackendKind::Claude),
        Ok("tool-restricted")
    );
    assert_eq!(consult_permission_mode(AgentBackendKind::Codex), "manual");
    assert_eq!(consult_permission_mode(AgentBackendKind::Claude), "plan");
    let mut claude = vec!["-p".to_string(), "--resume".to_string(), "sid".to_string()];
    apply_consult_isolation(AgentBackendKind::Claude, &mut claude);
    assert_eq!(
        claude,
        [
            "-p",
            "--resume",
            "sid",
            "--restricted",
            "--strict-mcp-config",
            "--tools",
            "Read,Glob,Grep"
        ]
    );
    for backend in [AgentBackendKind::Gemini, AgentBackendKind::Droid] {
        assert!(consult_reviewer_enforcement(backend).is_err());
    }
    let mut first = vec!["exec".to_string(), "--json".to_string(), "-".to_string()];
    apply_consult_isolation(AgentBackendKind::Codex, &mut first);
    assert_eq!(first, ["exec", "--ignore-user-config", "--json", "-"]);
    let mut resumed = vec![
        "exec".to_string(),
        "resume".to_string(),
        "--json".to_string(),
    ];
    apply_consult_isolation(AgentBackendKind::Codex, &mut resumed);
    assert_eq!(
        resumed,
        ["exec", "resume", "--ignore-user-config", "--json"]
    );
}

#[cfg(unix)]
fn write_fake_codex(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = dir.join("codex.log");
    let bin = dir.join("fake-codex.sh");
    fs::write(
        &bin,
        format!(
            r#"#!/bin/sh
prompt="$(cat)"
printf 'ARGS:%s|DEPTH:%s\n' "$*" "$SGIAN_CONSULT_DEPTH" >> "{log}"
printf '{{"type":"thread.started","thread_id":"codex-thread-1"}}\n'
case "$prompt" in
  *SLEEP*) sleep 30; exit 0 ;;
  *FAIL*)
    printf '{{"type":"turn.failed","error":{{"message":"reviewer blew up"}}}}\n'
    exit 0
    ;;
esac
printf '{{"type":"item.completed","item":{{"id":"m0","type":"agent_message","text":"Reading the code."}}}}\n'
printf '{{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"VERDICT: looks correct"}}}}\n'
printf '{{"type":"turn.completed","usage":{{"input_tokens":1,"output_tokens":1}}}}\n'
"#,
            log = log.display()
        ),
    )
    .expect("write fake codex");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    (bin, log)
}

#[cfg(unix)]
fn consult_ledger(client: &DaemonClient, pane_id: &str) -> Vec<Value> {
    let ledger: Value = client
        .request(DaemonRequest::PaneLedger {
            page: None,
            pane_id: pane_id.to_string(),
            limit: 0,
            verify: true,
        })
        .expect("pane ledger");
    ledger["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|record| {
            record["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("consult."))
        })
        .collect()
}

#[cfg(unix)]
fn start_consult(client: &DaemonClient, question: &str) -> Result<Value, String> {
    client.request(DaemonRequest::ConsultStart {
        holder: "asker@test".to_string(),
        reviewer: "codex".to_string(),
        reviewers: vec![],
        question: question.to_string(),
        paths: vec!["src/lib.rs".to_string()],
        model: None,
        pid: None,
    })
}

#[cfg(unix)]
fn wait_consult(client: &DaemonClient, consult_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let result: Value = client
            .request(DaemonRequest::ConsultResult {
                consult_id: consult_id.to_string(),
                wait_ms: Some(2_000),
            })
            .expect("consult result");
        if result["state"] != json!("running") {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "consultation never finished: {result}"
        );
    }
}

#[cfg(unix)]
#[test]
fn consultation_runs_a_read_only_reviewer_and_ledgers_start_and_finish() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (codex_bin, codex_log) = write_fake_codex(dir.path());
    // The workspace is configured for unattended agents; a reviewer must not
    // inherit that.
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_bin: Some(codex_bin.display().to_string()),
        agent_permission_mode: Some("bypassPermissions".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, dir.path().to_path_buf());
    let client = daemon.client();

    let agents: Value = client
        .request(DaemonRequest::ConsultAgents)
        .expect("consult agents");
    let codex = agents["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["reviewer"] == json!("codex"))
        .expect("codex listed");
    assert_eq!(codex["available"], json!(true));
    assert_eq!(codex["enforcement"], json!("sandboxed"));
    let gemini = agents["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["reviewer"] == json!("gemini"))
        .expect("gemini listed");
    assert_eq!(gemini["available"], json!(false));

    let started = start_consult(&client, "Is the parser right?").expect("start");
    let consult_id = started["consult_id"].as_str().unwrap().to_string();
    let pane_id = started["pane_id"].as_str().unwrap().to_string();
    assert!(consult_id.starts_with("c-"));
    assert_eq!(started["enforcement"], json!("sandboxed"));

    let result = wait_consult(&client, &consult_id);
    assert_eq!(result["state"], json!("done"), "{result}");
    assert_eq!(result["answer"], json!("VERDICT: looks correct"));
    assert_eq!(result["truncated"], json!(false));
    assert_eq!(result["pane_id"], json!(pane_id));
    // Reading again returns the same finished record.
    let again: Value = client
        .request(DaemonRequest::ConsultResult {
            consult_id: consult_id.clone(),
            wait_ms: None,
        })
        .expect("second read");
    assert_eq!(again["answer"], result["answer"]);

    // Read-only whatever the workspace mode, without the user's config, and
    // marked so the reviewer's own `sgian mcp` refuses to consult.
    let invoked = fs::read_to_string(&codex_log).expect("codex log");
    assert!(invoked.contains("sandbox_mode=\"read-only\""), "{invoked}");
    assert!(invoked.contains("--ignore-user-config"), "{invoked}");
    assert!(!invoked.contains("dangerously-bypass"), "{invoked}");
    assert!(invoked.contains("|DEPTH:1"), "{invoked}");

    let snapshot: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    assert!(snapshot.agent_specs[&pane_id].consult);
    assert_eq!(
        snapshot.agent_states[&pane_id].mode.as_deref(),
        Some("read-only")
    );
    assert!(!snapshot.agent_states[&pane_id].unattended);

    let records = consult_ledger(&client, &pane_id);
    assert_eq!(records.len(), 2, "{records:?}");
    let begun = &records[0];
    assert_eq!(begun["type"], json!("consult.started"));
    assert_eq!(begun["payload"]["consult"], json!(consult_id));
    assert_eq!(begun["payload"]["asker"], json!("asker@test"));
    assert_eq!(begun["payload"]["reviewer"], json!("codex"));
    assert_eq!(begun["payload"]["enforcement"], json!("sandboxed"));
    assert_eq!(begun["payload"]["paths"], json!(["src/lib.rs"]));
    assert_eq!(
        begun["payload"]["question_hash"],
        json!(crate::notes::note_hash(b"Is the parser right?"))
    );
    let ended = &records[1];
    assert_eq!(ended["type"], json!("consult.finished"));
    assert_eq!(ended["payload"]["state"], json!("done"));
    assert_eq!(
        ended["payload"]["answer_hash"],
        json!(crate::notes::note_hash(b"VERDICT: looks correct"))
    );

    // A person's follow-up in the reviewer pane is still read-only.
    let _: Value = client
        .request(DaemonRequest::SendAgentMessage {
            lease: AgentLease::default(),
            pane_id: pane_id.clone(),
            text: "and the tests?".to_string(),
            message_id: None,
        })
        .expect("follow-up");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let invoked = fs::read_to_string(&codex_log).unwrap_or_default();
        if invoked.lines().count() >= 2 {
            let second = invoked.lines().nth(1).unwrap();
            assert!(
                second.contains("exec resume --ignore-user-config"),
                "{second}"
            );
            assert!(second.contains("sandbox_mode=\"read-only\""), "{second}");
            break;
        }
        assert!(Instant::now() < deadline, "follow-up never ran");
        thread::sleep(Duration::from_millis(50));
    }

    // A reviewer's failure is a failed consultation with its message.
    let failing = start_consult(&client, "FAIL please").expect("start failing");
    let failed = wait_consult(&client, failing["consult_id"].as_str().unwrap());
    assert_eq!(failed["state"], json!("failed"), "{failed}");
    assert_eq!(failed["error"], json!("reviewer blew up"));
    assert!(failed.get("answer").is_none());

    // Refusals leave no pane behind.
    let pane_count = || -> usize {
        let snapshot: WorkspaceSnapshot = client
            .request(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap");
        snapshot.panes.len()
    };
    let panes_before = pane_count();
    for (reviewer, question, paths) in [
        ("gemini", "q", vec![]),
        ("nope", "q", vec![]),
        ("codex", "   ", vec![]),
        ("codex", "q", vec!["../outside".to_string()]),
    ] {
        let refused: Result<Value, String> = client.request(DaemonRequest::ConsultStart {
            holder: "asker@test".to_string(),
            reviewer: reviewer.to_string(),
            reviewers: vec![],
            question: question.to_string(),
            paths,
            model: None,
            pid: None,
        });
        assert!(refused.is_err(), "{reviewer}/{question:?} must be refused");
    }
    assert_eq!(panes_before, pane_count());
    let unknown: Result<Value, String> = client.request(DaemonRequest::ConsultResult {
        consult_id: "c-0000".to_string(),
        wait_ms: None,
    });
    assert!(unknown.unwrap_err().contains("unknown consultation"));

    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn consultation_limits_stop_a_slow_reviewer_and_cap_how_many_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (codex_bin, _log) = write_fake_codex(dir.path());
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_bin: Some(codex_bin.display().to_string()),
        consult_timeout_ms: Some(1_500),
        consult_max_running: Some(1),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, dir.path().to_path_buf());
    let client = daemon.client();

    let slow = start_consult(&client, "SLEEP on it").expect("start slow");
    let slow_id = slow["consult_id"].as_str().unwrap().to_string();
    let slow_pane = slow["pane_id"].as_str().unwrap().to_string();
    assert_eq!(slow["timeout_ms"], json!(1_500));

    let refused = start_consult(&client, "second").unwrap_err();
    assert!(refused.contains("consultation limit reached"), "{refused}");

    // Nobody asks for the result: the daemon's own sweep enforces the limit
    // and writes the record.
    let deadline = Instant::now() + Duration::from_secs(15);
    let finished = loop {
        let records = consult_ledger(&client, &slow_pane);
        if let Some(record) = records
            .iter()
            .find(|record| record["type"] == json!("consult.finished"))
        {
            break record.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the slow reviewer was never stopped"
        );
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(finished["payload"]["state"], json!("timed_out"));
    let result: Value = client
        .request(DaemonRequest::ConsultResult {
            consult_id: slow_id,
            wait_ms: None,
        })
        .expect("result");
    assert_eq!(result["state"], json!("timed_out"));
    assert!(result.get("answer").is_none());

    // The slot is free again.
    let next = start_consult(&client, "third").expect("start after timeout");
    let done = wait_consult(&client, next["consult_id"].as_str().unwrap());
    assert_eq!(done["state"], json!("done"));

    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn consultation_needs_write_scope_and_binds_the_asker_to_the_credential() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (codex_bin, _log) = write_fake_codex(dir.path());
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_bin: Some(codex_bin.display().to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, dir.path().to_path_buf());
    let client = daemon.client();
    let issue = |holder: &str, scopes: Vec<String>| -> String {
        let issued: Value = client
            .request(DaemonRequest::IdentityIssue {
                holder: holder.to_string(),
                scopes,
                ttl_secs: None,
            })
            .expect("issue");
        issued["token"].as_str().unwrap().to_string()
    };
    let consult_as = |holder: &str| DaemonRequest::ConsultStart {
        holder: holder.to_string(),
        reviewer: "codex".to_string(),
        reviewers: vec![],
        question: "q".to_string(),
        paths: vec![],
        model: None,
        pid: None,
    };

    let mut viewer = connect_with_client_token(&daemon, &issue("viewer", vec![])).expect("hello");
    let listed = viewer
        .request(&DaemonRequest::ConsultAgents)
        .expect("agents");
    assert!(listed.ok, "{listed:?}");
    let refused = viewer.request(&consult_as("viewer")).expect("reply");
    assert!(!refused.ok);
    assert!(refused.error.unwrap().contains("'write' scope required"));

    let mut writer = connect_with_client_token(&daemon, &issue("claude-1", vec!["write".into()]))
        .expect("hello");
    let forged = writer.request(&consult_as("someone-else")).expect("reply");
    assert!(!forged.ok);
    assert!(forged.error.unwrap().contains("does not match"));
    let started = writer.request(&consult_as("claude-1")).expect("reply");
    assert!(started.ok, "{started:?}");
    let pane_id = started.result["pane_id"].as_str().unwrap().to_string();
    assert_eq!(
        consult_ledger(&client, &pane_id)[0]["payload"]["asker"],
        json!("claude-1")
    );

    daemon.shutdown();
}

#[cfg(unix)]
fn start_claude_consult(client: &DaemonClient, question: &str) -> Value {
    client
        .request(DaemonRequest::ConsultStart {
            holder: "asker@test".to_string(),
            reviewer: "claude".to_string(),
            reviewers: vec![],
            question: question.to_string(),
            paths: vec![],
            model: None,
            pid: None,
        })
        .expect("start claude consult")
}

#[cfg(unix)]
fn await_pane_ended(client: &DaemonClient, pane_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let found: Value = client
            .request(DaemonRequest::Find {
                command: None,
                title: None,
                cwd: None,
                state: Some(PaneRuntimeState::Ended),
            })
            .expect("find");
        if find_ids(&found).iter().any(|id| id == pane_id) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the reviewer's CLI was left running: {found}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(unix)]
#[test]
fn claude_reviewer_is_tool_restricted_denied_approvals_and_ended_after_its_turn() {
    let fake = install_fake_claude();
    let config = Config {
        agent_permission_mode: Some("bypassPermissions".to_string()),
        ..agent_test_config(&fake)
    };
    let workspace = tempfile::tempdir().expect("workspace");
    let daemon = TestDaemon::spawn_with_cwd(config, workspace.path().to_path_buf());
    let client = daemon.client();

    let agents: Value = client
        .request(DaemonRequest::ConsultAgents)
        .expect("consult agents");
    let claude = agents["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["reviewer"] == json!("claude"))
        .expect("claude listed");
    assert_eq!(claude["available"], json!(true));
    assert_eq!(claude["enforcement"], json!("tool-restricted"));

    let started = start_claude_consult(&client, "Is the parser right?");
    assert_eq!(started["enforcement"], json!("tool-restricted"));
    let pane_id = started["pane_id"].as_str().unwrap().to_string();

    // Before the turn ends the pane reports the reviewer's own mode, not the
    // workspace's unattended one.
    let snapshot: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    assert_eq!(
        snapshot.agent_states[&pane_id].mode.as_deref(),
        Some("plan")
    );
    assert!(!snapshot.agent_states[&pane_id].unattended);

    let result = wait_consult(&client, started["consult_id"].as_str().unwrap());
    assert_eq!(result["state"], json!("done"), "{result}");
    assert_eq!(result["answer"], json!("echo reply"));

    let invoked = fs::read_to_string(&fake.log).expect("driver log");
    let argv = invoked.lines().next().expect("argv line");
    assert!(argv.contains("--permission-mode plan"), "{argv}");
    assert!(
        argv.ends_with("--restricted --strict-mcp-config --tools Read,Glob,Grep"),
        "{argv}"
    );
    assert!(!argv.contains("bypassPermissions"), "{argv}");

    // Its one turn over, the CLI is stopped; the pane and its record stay.
    await_pane_ended(&client, &pane_id);
    let records = consult_ledger(&client, &pane_id);
    assert_eq!(
        records[0]["payload"]["enforcement"],
        json!("tool-restricted")
    );
    assert_eq!(records[1]["payload"]["state"], json!("done"));

    // A reviewer that asks for approval is told no at once, long before the
    // approval timeout, and its turn goes on to its end.
    let asking = start_claude_consult(&client, "ask-permission to run something");
    let began = Instant::now();
    let asked = wait_consult(&client, asking["consult_id"].as_str().unwrap());
    assert!(began.elapsed() < Duration::from_secs(10), "{asked}");
    assert_eq!(asked["state"], json!("failed"), "{asked}");
    assert_eq!(
        asked["error"],
        json!("the reviewer finished without an answer")
    );
    let invoked = fs::read_to_string(&fake.log).expect("driver log");
    assert!(invoked.contains(r#""behavior":"deny""#), "{invoked}");
    assert!(invoked.contains("read-only consultation"), "{invoked}");
    assert!(!invoked.contains(r#""behavior":"allow""#), "{invoked}");

    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn claude_reviewer_that_never_finishes_is_stopped_at_the_limit() {
    let fake = install_fake_claude();
    let config = Config {
        consult_timeout_ms: Some(1_500),
        ..agent_test_config(&fake)
    };
    let workspace = tempfile::tempdir().expect("workspace");
    let daemon = TestDaemon::spawn_with_cwd(config, workspace.path().to_path_buf());
    let client = daemon.client();

    let started = start_claude_consult(&client, "hang on this one");
    let pane_id = started["pane_id"].as_str().unwrap().to_string();
    let result = wait_consult(&client, started["consult_id"].as_str().unwrap());
    assert_eq!(result["state"], json!("timed_out"), "{result}");
    assert!(result.get("answer").is_none());
    await_pane_ended(&client, &pane_id);
    let records = consult_ledger(&client, &pane_id);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[1]["payload"]["state"], json!("timed_out"));

    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn finished_claude_reviewer_stays_stopped_across_a_daemon_restart() {
    let fake = install_fake_claude();
    let workspace = tempfile::tempdir().expect("workspace");
    let mut daemon =
        TestDaemon::spawn_with_cwd(agent_test_config(&fake), workspace.path().to_path_buf());
    let client = daemon.client();
    let started = start_claude_consult(&client, "Is the parser right?");
    let pane_id = started["pane_id"].as_str().unwrap().to_string();
    let result = wait_consult(&client, started["consult_id"].as_str().unwrap());
    assert_eq!(result["state"], json!("done"), "{result}");
    await_pane_ended(&client, &pane_id);
    let spawns = |log: &Path| {
        fs::read_to_string(log)
            .expect("driver log")
            .lines()
            .filter(|line| line.contains("--strict-mcp-config"))
            .count()
    };
    assert_eq!(spawns(&fake.log), 1);

    // A restart brings every pane back. The reviewer's CLI must not be
    // started again to sit idle.
    daemon.restart(agent_test_config(&fake));
    let client = daemon.client();
    let _: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap after restart");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        spawns(&fake.log),
        1,
        "the finished reviewer's CLI was started again on restart"
    );
    await_pane_ended(&client, &pane_id);

    // A person's follow-up starts it, still restricted.
    client
        .request::<CommandOk>(DaemonRequest::SendAgentMessage {
            lease: AgentLease::default(),
            message_id: None,
            pane_id: pane_id.clone(),
            text: "and the lexer?".to_string(),
        })
        .expect("follow-up");
    let deadline = Instant::now() + Duration::from_secs(10);
    while spawns(&fake.log) < 2 {
        assert!(Instant::now() < deadline, "the follow-up started no CLI");
        thread::sleep(Duration::from_millis(50));
    }
    let invoked = fs::read_to_string(&fake.log).expect("driver log");
    let argv = invoked
        .lines()
        .rfind(|line| line.contains("--strict-mcp-config"))
        .expect("second argv");
    assert!(argv.contains("--permission-mode plan"), "{argv}");
    assert!(
        argv.ends_with("--restricted --strict-mcp-config --tools Read,Glob,Grep"),
        "{argv}"
    );

    daemon.shutdown();
}

#[derive(Default)]
struct RecordingBackend {
    calls: RefCell<Vec<String>>,
}

impl McpBackend for RecordingBackend {
    fn agents(&self) -> Result<Value, String> {
        self.calls.borrow_mut().push("agents".to_string());
        Ok(json!({ "reviewers": [] }))
    }

    fn consult(&self, args: ConsultArgs) -> Result<Value, String> {
        if !args.reviewers.is_empty() {
            self.calls.borrow_mut().push(format!(
                "consult-group {:?} {:?}",
                args.reviewers, args.question
            ));
            return Ok(json!({ "group_id": "g-1" }));
        }
        self.calls.borrow_mut().push(format!(
            "consult {} {:?} {:?} {:?}",
            args.reviewer, args.question, args.paths, args.model
        ));
        if args.reviewer == "droid" {
            return Err("'droid' cannot review: no reviewer".to_string());
        }
        Ok(json!({ "consult_id": "c-1" }))
    }

    fn consult_result(&self, consult_id: String, wait_ms: Option<u64>) -> Result<Value, String> {
        self.calls
            .borrow_mut()
            .push(format!("result {consult_id} {wait_ms:?}"));
        Ok(json!({ "state": "done", "answer": "fine" }))
    }

    // The pane tools have their own recorder in `mcp_panes.rs`.
    fn pane_control(&self) -> Result<PaneControl, String> {
        Err("no daemon".to_string())
    }
    fn panes(&self) -> Result<Value, String> {
        unreachable!()
    }
    fn pane_read(&self, _pane: &str, _last: Option<usize>) -> Result<Value, String> {
        unreachable!()
    }
    fn pane_wait(&self, _pane: &str, _until: PaneWait, _wait_ms: u64) -> Result<Value, String> {
        unreachable!()
    }
    fn pane_keyboard(
        &self,
        _pane: &str,
        _action: KeyboardAction,
        _holder: &str,
        _note: Option<String>,
    ) -> Result<Value, String> {
        unreachable!()
    }
    fn pane_send(
        &self,
        _pane: &str,
        _holder: &str,
        _text: String,
        _submit: bool,
    ) -> Result<Value, String> {
        unreachable!()
    }
}

fn mcp_roundtrip(backend: &RecordingBackend, input: &str, inside: bool) -> Vec<Value> {
    let mut out = Vec::new();
    mcp_serve(backend, input.as_bytes(), &mut out, inside).expect("serve");
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("each reply is one JSON line"))
        .collect()
}

fn mcp_lines(out: Vec<u8>) -> Vec<Value> {
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("each reply is one JSON line"))
        .collect()
}

#[test]
fn mcp_server_starts_a_daemon_only_for_a_consultation() {
    const HANDSHAKE: &str = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        "\n",
    );
    const AGENTS: &str = r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sgian_agents","arguments":{}}}"#;

    const CONSULT: &str = r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sgian_consult","arguments":{"reviewer":"codex","question":"Is it right?"}}}"#;

    // An agent that starts the server, lists its tools and never calls one
    // must not cause a daemon to be reached or started.
    let spawns = Cell::new(0);
    let refuse = || -> Result<DaemonClient, String> {
        spawns.set(spawns.get() + 1);
        Err("no daemon here".to_string())
    };
    let looks = Cell::new(0);
    let none_running = || -> Result<DaemonClient, String> {
        looks.set(looks.get() + 1);
        Err("no daemon running".to_string())
    };
    let folder = tempfile::tempdir().expect("folder");
    let local = || -> Result<Value, String> {
        Ok(consult_agents_listing(&Config::default(), folder.path()))
    };
    let mut out = Vec::new();
    mcp_serve(
        &DaemonBackend::new(&refuse, &none_running, &local),
        HANDSHAKE.as_bytes(),
        &mut out,
        false,
    )
    .expect("serve");
    let replies = mcp_lines(out);
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 8);
    assert_eq!((spawns.get(), looks.get()), (0, 0));

    // Listing the reviewers looks for a running daemon and, finding none,
    // answers from the configuration without starting one: some agents
    // call the listing before a person has agreed to anything. Only the
    // consultation that follows starts a daemon, and a failure to is the
    // tool's error.
    let mut out = Vec::new();
    mcp_serve(
        &DaemonBackend::new(&refuse, &none_running, &local),
        format!("{HANDSHAKE}{AGENTS}\n{CONSULT}\n").as_bytes(),
        &mut out,
        false,
    )
    .expect("serve");
    let replies = mcp_lines(out);
    assert_eq!((spawns.get(), looks.get()), (1, 1));
    assert_ne!(replies[2]["result"]["isError"], json!(true), "{replies:?}");
    let listed: Value = serde_json::from_str(
        replies[2]["result"]["content"][0]["text"]
            .as_str()
            .expect("listing text"),
    )
    .expect("listing json");
    assert_eq!(
        listed,
        consult_agents_listing(&Config::default(), folder.path())
    );
    assert_eq!(replies[3]["result"]["isError"], json!(true), "{replies:?}");
    assert!(
        replies[3]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no daemon here"),
        "{replies:?}"
    );

    // With a daemon already running the listing is the daemon's, the
    // local one is not used, and still nothing is started.
    let daemon = TestDaemon::spawn(Config::default());
    let spawns = Cell::new(0);
    let refuse = || -> Result<DaemonClient, String> {
        spawns.set(spawns.get() + 1);
        Err("no daemon here".to_string())
    };
    let running = || -> Result<DaemonClient, String> { Ok(daemon.client()) };
    let unused = || -> Result<Value, String> { Err("the local listing was used".to_string()) };
    let mut out = Vec::new();
    mcp_serve(
        &DaemonBackend::new(&refuse, &running, &unused),
        format!(
            "{HANDSHAKE}{AGENTS}\n{}\n",
            AGENTS.replace(r#""id":3"#, r#""id":4"#)
        )
        .as_bytes(),
        &mut out,
        false,
    )
    .expect("serve");
    let replies = mcp_lines(out);
    assert_eq!(spawns.get(), 0);
    for reply in &replies[2..] {
        assert_ne!(reply["result"]["isError"], json!(true), "{reply}");
        let listed: Value =
            serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap())
                .expect("listing json");
        // The daemon and the server without one give the same answer.
        assert_eq!(
            listed,
            consult_agents_listing(&Config::default(), &daemon.cwd)
        );
    }

    // A consultation still connects once, however many calls follow. The
    // reviewer is one the daemon refuses, so no real agent CLI is started.
    let refused = CONSULT.replace("codex", "nobody");
    let connects = Cell::new(0);
    let connect = || -> Result<DaemonClient, String> {
        connects.set(connects.get() + 1);
        Ok(daemon.client())
    };
    let mut out = Vec::new();
    mcp_serve(
        &DaemonBackend::new(&connect, &running, &unused),
        format!(
            "{HANDSHAKE}{refused}\n{}\n{AGENTS}\n",
            refused.replace(r#""id":4"#, r#""id":5"#)
        )
        .as_bytes(),
        &mut out,
        false,
    )
    .expect("serve");
    let replies = mcp_lines(out);
    assert_eq!(replies.len(), 5);
    for reply in &replies[2..4] {
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("unknown reviewer"),
            "{reply}"
        );
    }
    assert_eq!(connects.get(), 1);
    daemon.shutdown();
}

#[test]
fn mcp_server_speaks_the_protocol_and_maps_tools_to_the_backend() {
    let backend = RecordingBackend::default();
    let input = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"sgian_agents"}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sgian_consult","arguments":{"reviewer":"codex","question":"ok?","paths":["src"],"model":"gpt-x"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"sgian_consult_result","arguments":{"consult_id":"c-1","wait_ms":500}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"sgian_consult","arguments":{"reviewer":"droid","question":"ok?"}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"sgian_consult","arguments":{"reviewer":"codex"}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"nope"}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"resources/list"}"#,
        "",
        "not json",
        r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#,
    ]
    .join("\n");
    let replies = mcp_roundtrip(&backend, &input, false);
    // One reply per request; the notification and the blank line get none.
    assert_eq!(replies.len(), 11, "{replies:?}");

    assert_eq!(replies[0]["id"], json!(1));
    assert_eq!(replies[0]["result"]["protocolVersion"], json!("2025-03-26"));
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], json!("sgian"));
    assert!(replies[0]["result"]["capabilities"]["tools"].is_object());

    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "sgian_agents",
            "sgian_consult",
            "sgian_consult_result",
            "sgian_panes",
            "sgian_pane_read",
            "sgian_pane_wait",
            "sgian_pane_keyboard",
            "sgian_pane_send"
        ]
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], json!("object"));
        assert!(tool["description"].as_str().unwrap().len() > 40);
    }

    assert_eq!(replies[2]["id"], json!("a"));
    assert_eq!(replies[2]["result"]["isError"], json!(false));
    let consult_text = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(consult_text).unwrap(),
        json!({ "consult_id": "c-1" })
    );
    assert_eq!(replies[4]["result"]["isError"], json!(false));
    // A tool's own failure is an error result the model can read, not a
    // protocol error.
    assert_eq!(replies[5]["result"]["isError"], json!(true));
    assert!(replies[5]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("cannot review"));
    assert_eq!(replies[6]["result"]["isError"], json!(true));
    assert!(replies[6]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("'question' is required"));
    assert_eq!(replies[7]["result"]["isError"], json!(true));
    assert_eq!(replies[8]["error"]["code"], json!(-32601));
    assert_eq!(replies[9]["error"]["code"], json!(-32700));
    assert_eq!(replies[10]["result"], json!({}));

    assert_eq!(
        *backend.calls.borrow(),
        [
            "agents",
            r#"consult codex "ok?" ["src"] Some("gpt-x")"#,
            "result c-1 Some(500)",
            r#"consult droid "ok?" [] None"#,
        ]
    );

    // An unknown protocol revision is answered with one this server knows.
    let fallback = mcp_roundtrip(
        &backend,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        false,
    );
    assert_eq!(
        fallback[0]["result"]["protocolVersion"],
        json!("2025-06-18")
    );
}

#[test]
fn mcp_server_refuses_to_consult_from_inside_a_consultation() {
    let backend = RecordingBackend::default();
    let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sgian_consult","arguments":{"reviewer":"codex","question":"ok?"}}}"#;
    let replies = mcp_roundtrip(&backend, call, true);
    assert_eq!(replies[0]["result"]["isError"], json!(true));
    assert!(replies[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("a reviewer cannot consult"));
    assert!(backend.calls.borrow().is_empty());
    // Reading is still allowed there.
    let listed = mcp_roundtrip(
        &backend,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"sgian_agents"}}"#,
        true,
    );
    assert_eq!(listed[0]["result"]["isError"], json!(false));
}

// ---------- sgian mcp install (step 3) ----------

use crate::mcp_install::*;

fn install_dirs(root: &Path) -> McpInstallDirs {
    McpInstallDirs {
        claude: root.join("claude-home"),
        codex: root.join("codex-home"),
        antigravity: root.join("agy-home"),
    }
}

#[test]
fn install_plans_use_each_agents_own_command_and_skill_folder() {
    let root = tempfile::tempdir().expect("root");
    let dirs = install_dirs(root.path());
    let exe = Path::new("/opt/sgian/bin/sgian");

    let claude =
        mcp_install_plan(McpClient::Claude, "claude", exe, &dirs, None, true).expect("claude");
    assert_eq!(
        claude.args,
        [
            "mcp",
            "add",
            "--scope",
            "user",
            "sgian",
            "--",
            "/opt/sgian/bin/sgian",
            "mcp"
        ]
    );
    assert_eq!(
        claude.skill_path.as_deref(),
        Some(
            root.path()
                .join("claude-home/skills/sgian-consult/SKILL.md")
                .as_path()
        )
    );
    let project = mcp_install_plan(
        McpClient::Claude,
        "claude",
        exe,
        &dirs,
        Some("project"),
        false,
    )
    .expect("project scope");
    assert_eq!(project.args[2..4], ["--scope", "project"]);
    assert_eq!(project.skill_path, None);
    assert_eq!(project.panes_skill_path, None);
    assert_eq!(
        claude.panes_skill_path.as_deref(),
        Some(
            root.path()
                .join("claude-home/skills/sgian-panes/SKILL.md")
                .as_path()
        )
    );
    assert!(mcp_install_plan(
        McpClient::Claude,
        "claude",
        exe,
        &dirs,
        Some("global"),
        true
    )
    .is_err());

    let codex = mcp_install_plan(McpClient::Codex, "codex", exe, &dirs, None, true).expect("codex");
    assert_eq!(
        codex.args,
        ["mcp", "add", "sgian", "--", "/opt/sgian/bin/sgian", "mcp"]
    );
    assert_eq!(
        codex.skill_path.as_deref(),
        Some(
            root.path()
                .join("codex-home/skills/sgian-consult/SKILL.md")
                .as_path()
        )
    );
    assert!(mcp_install_plan(McpClient::Codex, "codex", exe, &dirs, Some("user"), true).is_err());

    let agy = mcp_install_plan(McpClient::Antigravity, "agy", exe, &dirs, None, true).expect("agy");
    assert_eq!(agy.args, codex.args);
    assert_eq!(
        agy.skill_path.as_deref(),
        Some(
            root.path()
                .join("agy-home/skills/sgian-consult/SKILL.md")
                .as_path()
        )
    );

    // No plan pre-approves a tool or touches a permission setting.
    for plan in [&claude, &codex, &agy] {
        let line = plan_command_line(plan);
        assert!(!line.contains("allow") && !line.contains("permission") && !line.contains("trust"));
    }
    assert_eq!(shell_word("/a b/sgian"), "'/a b/sgian'");
    assert_eq!(shell_word("it's"), "'it'\\''s'");
    assert_eq!(shell_word("--scope"), "--scope");
}

#[test]
fn install_arguments_are_parsed_and_unknown_ones_refused() {
    let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let parsed = parse_mcp_install_args(&args(&["agy", "--apply", "--no-skill"])).expect("parse");
    assert_eq!(parsed.client, McpClient::Antigravity);
    assert!(parsed.apply && !parsed.with_skill);
    let dry = parse_mcp_install_args(&args(&["claude", "--scope", "local"])).expect("parse");
    assert!(!dry.apply && dry.with_skill);
    assert_eq!(dry.scope.as_deref(), Some("local"));
    assert!(parse_mcp_install_args(&args(&[])).is_err());
    assert!(parse_mcp_install_args(&args(&["gemini"])).is_err());
    assert!(parse_mcp_install_args(&args(&["claude", "--yes"])).is_err());
    assert!(parse_mcp_install_args(&args(&["claude", "codex"])).is_err());
    assert!(parse_mcp_install_args(&args(&["claude", "--scope"])).is_err());
}

#[test]
fn the_shipped_skill_is_a_valid_skill_and_names_the_real_tools() {
    let (front, body) = CONSULT_SKILL
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .expect("front matter");
    assert!(front.lines().any(|line| line == "name: sgian-consult"));
    assert!(front.lines().any(|line| line.starts_with("description: ")));
    // Every tool the skill tells an agent to call is one the server offers,
    // and it names all the consultation tools. The pane tools are not this
    // skill's subject (docs/design/mcp-pane-control.md).
    let tools = crate::mcp::mcp_tools();
    for tool in tools.as_array().expect("tools") {
        let name = tool["name"].as_str().expect("name");
        if name.starts_with("sgian_pane") {
            continue;
        }
        assert!(body.contains(name), "skill does not mention {name}");
    }
    for word in body.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
        if word.starts_with("sgian_") {
            assert!(
                tools
                    .as_array()
                    .expect("tools")
                    .iter()
                    .any(|tool| tool["name"] == word),
                "skill names a tool that does not exist: {word}"
            );
        }
    }
    // The wait it recommends is the one the daemon allows.
    assert!(body.contains(&CONSULT_WAIT_MAX_MS.to_string()));
    let installed = installed_text(CONSULT_SKILL);
    assert!(installed.starts_with("---\nname: sgian-consult\n"));
    assert!(installed.contains(CONSULT_SKILL_MARKER));
    assert!(installed.ends_with(body));
}

#[cfg(unix)]
#[test]
fn applying_an_install_runs_the_agents_cli_and_writes_only_its_own_skill() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().expect("root");
    let log = root.path().join("args.log");
    let fake = root.path().join("fake-agent");
    fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n[ \"$FAKE_FAIL\" = 1 ] && exit 3\nexit 0\n",
            log.display()
        ),
    )
    .expect("write fake");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
    let dirs = install_dirs(root.path());
    let exe = Path::new("/opt/sgian/bin/sgian");
    let plan = mcp_install_plan(
        McpClient::Codex,
        fake.to_str().expect("utf8"),
        exe,
        &dirs,
        None,
        true,
    )
    .expect("plan");
    let skill = plan.skill_path.clone().expect("skill path");
    let panes_skill = plan.panes_skill_path.clone().expect("panes skill path");

    apply_mcp_install(&plan).expect("apply");
    assert_eq!(
        fs::read_to_string(&log).expect("log"),
        "mcp\nadd\nsgian\n--\n/opt/sgian/bin/sgian\nmcp\n"
    );
    assert_eq!(
        fs::read_to_string(&skill).expect("skill"),
        installed_text(CONSULT_SKILL)
    );
    assert_eq!(
        fs::read_to_string(&panes_skill).expect("panes skill"),
        installed_text(PANES_SKILL)
    );
    // Nothing but the skills was written under the agent's folder.
    let written: Vec<_> = fs::read_dir(root.path().join("codex-home"))
        .expect("codex home")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(written, ["skills"]);

    // A second install replaces its own copy.
    fs::write(&skill, format!("stale\n{CONSULT_SKILL_MARKER}\n")).expect("stale");
    apply_mcp_install(&plan).expect("reapply");
    assert_eq!(
        fs::read_to_string(&skill).expect("skill"),
        installed_text(CONSULT_SKILL)
    );

    // A skill a person wrote under the same name is left alone.
    fs::write(&skill, "---\nname: sgian-consult\n---\nmine\n").expect("own skill");
    let error = apply_mcp_install(&plan).expect_err("must not overwrite");
    assert!(error.contains("was not written by sgian"), "{error}");
    assert!(fs::read_to_string(&skill)
        .expect("skill")
        .ends_with("mine\n"));

    // The same for the panes skill, and then neither file is touched: the
    // consult skill is not rewritten when the panes skill is in the way.
    fs::write(&skill, format!("stale\n{CONSULT_SKILL_MARKER}\n")).expect("stale");
    fs::write(&panes_skill, "---\nname: sgian-panes\n---\nmine\n").expect("own panes skill");
    let error = apply_mcp_install(&plan).expect_err("must not overwrite");
    assert!(error.contains("sgian-panes"), "{error}");
    assert_eq!(
        fs::read_to_string(&skill).expect("skill"),
        format!("stale\n{CONSULT_SKILL_MARKER}\n")
    );
    assert_eq!(
        fs::read_to_string(&panes_skill).expect("panes skill"),
        "---\nname: sgian-panes\n---\nmine\n"
    );

    // A missing CLI is reported with the override to set.
    let missing = McpInstallPlan {
        program: root.path().join("nope").to_string_lossy().into_owned(),
        ..plan.clone()
    };
    let error = apply_mcp_install(&missing).expect_err("missing cli");
    assert!(error.contains("SGIAN_CODEX_BIN"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_failed_registration_writes_no_skill() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().expect("root");
    let fake = root.path().join("fake-agent");
    fs::write(&fake, "#!/bin/sh\nexit 3\n").expect("write fake");
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
    let plan = mcp_install_plan(
        McpClient::Claude,
        fake.to_str().expect("utf8"),
        Path::new("/opt/sgian/bin/sgian"),
        &install_dirs(root.path()),
        None,
        true,
    )
    .expect("plan");
    let error = apply_mcp_install(&plan).expect_err("must fail");
    assert!(error.contains("nothing else was changed"), "{error}");
    assert!(!root.path().join("claude-home").exists());
}

// ---------- Antigravity reviewer (step 4) ----------

#[test]
fn antigravity_events_args_and_reviewer_settings() {
    let adapter = AgentBackendKind::Antigravity.adapter();
    assert_eq!(
        AgentBackendKind::parse("agy"),
        Some(AgentBackendKind::Antigravity)
    );
    assert_eq!(AgentBackendKind::Antigravity.as_str(), "antigravity");
    assert!(adapter.per_turn_process);
    assert_eq!(adapter.default_bin, "agy");

    // Modes map to agy's flags; manual leaves the person's settings alone.
    assert_eq!(
        (adapter.spawn_args)("manual", None, None),
        ["--output-format", "stream-json"]
    );
    assert_eq!(
        (adapter.spawn_args)("plan", Some("gemini-3-pro"), Some("conv-1")),
        [
            "--output-format",
            "stream-json",
            "--mode",
            "plan",
            "--model",
            "gemini-3-pro",
            "--conversation",
            "conv-1"
        ]
    );
    assert!((adapter.spawn_args)("bypassPermissions", None, None)
        .contains(&"--dangerously-skip-permissions".to_string()));
    assert!(is_unattended_mode(Some((adapter
        .effective_permission_mode)(
        "bypassPermissions"
    ))));
    assert!(!is_unattended_mode(Some((adapter
        .effective_permission_mode)(
        "manual"
    ))));
    // The prompt rides on `-p=` so a leading dash is not read as a flag.
    assert_eq!(
        (adapter.prompt_arg.expect("prompt arg"))("--mode auto"),
        "-p=--mode auto"
    );

    // A reviewer: read-only settings for this run, and no mode of its own.
    assert_eq!(
        consult_reviewer_enforcement(AgentBackendKind::Antigravity),
        Ok("deny-rules")
    );
    assert_eq!(
        consult_permission_mode(AgentBackendKind::Antigravity),
        "manual"
    );
    let mut args = (adapter.spawn_args)("manual", None, None);
    apply_consult_isolation(AgentBackendKind::Antigravity, &mut args);
    assert_eq!(args[2..4], ["--sandbox", "--settings"]);
    let settings: Value = serde_json::from_str(&args[4]).expect("settings are JSON");
    assert_eq!(settings["toolPermission"], json!("request-review"));
    let deny = settings["permissions"]["deny"].as_array().expect("deny");
    for rule in [
        "write_file(*)",
        "command(*)",
        "mcp(*)",
        "execute_url(*)",
        "download_url(*)",
        "read_url(*)",
    ] {
        assert!(deny.contains(&json!(rule)), "missing deny rule {rule}");
    }
    assert!(settings["permissions"].get("allow").is_none());

    // Events, as agy 1.6.1 writes them.
    let norm = normalize_antigravity_agent_event;
    assert_eq!(
        norm(&json!({"event": "init", "conversation_id": "conv-9", "init": {"cwd": "/w"}})),
        [json!({"kind": "session", "session_id": "conv-9"})]
    );
    let step = |fields: Value| {
        let mut update = json!({"conversation_id": "conv-9"});
        update
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        json!({"event": "step_update", "step_update": update})
    };
    assert!(norm(&step(
        json!({"step_index": 0, "state": "DONE", "step_type": "user_input"})
    ))
    .is_empty());
    assert_eq!(
        norm(&step(json!({"step_index": 1, "state": "ACTIVE",
            "step_type": "agent_response", "text_delta": "Hel"}))),
        [json!({"kind": "text_delta", "text": "Hel"})]
    );
    assert_eq!(
        norm(&step(json!({"step_index": 1, "state": "DONE",
            "step_type": "agent_response", "text_delta": "lo"}))),
        [
            json!({"kind": "text_delta", "text": "lo"}),
            json!({"kind": "message_complete"})
        ]
    );
    assert_eq!(
        norm(&step(
            json!({"step_index": 2, "state": "ACTIVE", "step_type": "tool",
            "tool_name": "read_file",
            "tool_info": {"name": "read_file", "parameters": {"Path": "/w/a.rs"}}})
        )),
        [
            json!({"kind": "tool_use", "id": "step-2", "name": "read_file",
            "input": {"Path": "/w/a.rs"}})
        ]
    );
    assert_eq!(
        norm(&step(
            json!({"step_index": 2, "state": "DONE", "step_type": "tool",
            "tool_name": "read_file",
            "tool_info": {"name": "read_file", "output": "2 lines"}})
        )),
        [
            json!({"kind": "tool_result", "tool_use_id": "step-2", "content": "2 lines",
            "is_error": false})
        ]
    );
    assert_eq!(
        norm(&step(
            json!({"step_index": 3, "state": "ERROR", "step_type": "tool",
            "tool_name": "write_file",
            "tool_info": {"name": "write_file",
                "error": {"type": "TOOL_ERROR", "message": "Permission denied"}}})
        )),
        [json!({"kind": "tool_result", "tool_use_id": "step-3",
            "content": "Permission denied", "is_error": true})]
    );
    let done = norm(&json!({"event": "result", "result": {"status": "SUCCESS",
        "response": "Hello", "duration_seconds": 1.5, "usage": {"total_tokens": 7}}}));
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["subtype"], json!("success"));
    assert_eq!(done[0]["is_error"], json!(false));
    // The agent's figure runs from the session's start, so it is not a turn time.
    assert!(done[0].get("duration_ms").is_none());
    assert!(done[0].get("result").is_none());
    let failed = norm(&json!({"event": "result", "result": {"status": "ERROR",
        "response": "", "error": "not signed in"}}));
    assert_eq!(
        failed[0],
        json!({"kind": "error", "message": "not signed in"})
    );
    assert_eq!(failed[1]["subtype"], json!("error_during_execution"));
    assert_eq!(failed[1]["result"], json!("not signed in"));

    // Narration and answer arrive as separate steps: the last one is the answer.
    let mut log = vec![json!({"kind": "user_message"})];
    for raw in [
        step(
            json!({"step_index": 1, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "Reading."}),
        ),
        step(
            json!({"step_index": 1, "state": "DONE", "step_type": "agent_response", "text_delta": "\n"}),
        ),
        step(
            json!({"step_index": 3, "state": "ACTIVE", "step_type": "agent_response", "text_delta": "It is "}),
        ),
        step(
            json!({"step_index": 3, "state": "DONE", "step_type": "agent_response", "text_delta": "wrong."}),
        ),
        json!({"event": "result", "result": {"status": "SUCCESS", "response": "Reading.\nIt is wrong."}}),
    ] {
        log.extend(norm(&raw));
    }
    let outcome = consult_outcome(&log);
    assert_eq!(outcome.subtype.as_deref(), Some("success"));
    assert_eq!(outcome.answer.as_deref(), Some("It is wrong."));
}

#[cfg(unix)]
fn write_fake_agy(dir: &Path) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let log = dir.join("agy.log");
    let bin = dir.join("fake-agy.sh");
    fs::write(
        &bin,
        format!(
            r#"#!/bin/sh
stdin="$(cat)"
for arg in "$@"; do printf 'ARG:%s\n' "$arg" >> "{log}"; done
printf 'STDIN:[%s]|DEPTH:%s\n' "$stdin" "$SGIAN_CONSULT_DEPTH" >> "{log}"
printf '{{"event":"init","conversation_id":"agy-conv-1","init":{{"cwd":"/w","permission_mode":"request-review"}}}}\n'
printf '{{"event":"step_update","step_update":{{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Reading the code."}}}}\n'
printf '{{"event":"step_update","step_update":{{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":""}}}}\n'
printf '{{"event":"step_update","step_update":{{"step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"VERDICT: "}}}}\n'
printf '{{"event":"step_update","step_update":{{"step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"off by one"}}}}\n'
printf '{{"event":"result","result":{{"status":"SUCCESS","response":"Reading the code.VERDICT: off by one","duration_seconds":0.1}}}}\n'
"#,
            log = log.display()
        ),
    )
    .expect("write fake agy");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    (bin, log)
}

#[cfg(unix)]
#[test]
fn antigravity_reviewer_runs_under_deny_rules_with_the_prompt_as_an_argument() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (agy_bin, agy_log) = write_fake_agy(dir.path());
    // The workspace is configured for unattended agents; a reviewer must not
    // inherit that.
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_antigravity_bin: Some(agy_bin.display().to_string()),
        agent_permission_mode: Some("bypassPermissions".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, dir.path().to_path_buf());
    let client = daemon.client();

    let agents: Value = client
        .request(DaemonRequest::ConsultAgents)
        .expect("consult agents");
    let listed = agents["reviewers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["reviewer"] == json!("antigravity"))
        .expect("antigravity listed");
    assert_eq!(listed["available"], json!(true));
    assert_eq!(listed["enforcement"], json!("deny-rules"));

    let started: Value = client
        .request(DaemonRequest::ConsultStart {
            holder: "asker@test".to_string(),
            // The short name is accepted and recorded as the full one.
            reviewer: "agy".to_string(),
            reviewers: vec![],
            question: "-- is the loop bound right?".to_string(),
            paths: vec![],
            model: None,
            pid: None,
        })
        .expect("start antigravity consult");
    assert_eq!(started["reviewer"], json!("antigravity"));
    assert_eq!(started["enforcement"], json!("deny-rules"));
    let consult_id = started["consult_id"].as_str().unwrap().to_string();
    let result = wait_consult(&client, &consult_id);
    assert_eq!(result["state"], json!("done"), "{result}");
    assert_eq!(result["answer"], json!("VERDICT: off by one"));

    let invoked = fs::read_to_string(&agy_log).expect("agy log");
    let args: Vec<&str> = invoked
        .lines()
        .filter_map(|line| line.strip_prefix("ARG:"))
        .collect();
    assert_eq!(
        args[0..4],
        ["--output-format", "stream-json", "--sandbox", "--settings"]
    );
    assert_eq!(args[4], CONSULT_ANTIGRAVITY_SETTINGS);
    assert!(
        !invoked.contains("--dangerously-skip-permissions") && !invoked.contains("ARG:--mode"),
        "a reviewer inherited the workspace's permission mode: {invoked}"
    );
    // The prompt is one argument attached to -p (it spans lines), and stdin
    // is empty.
    assert!(invoked.contains("ARG:-p=You are asked"), "{invoked}");
    assert!(invoked.contains("-- is the loop bound right?"), "{invoked}");
    assert!(invoked.contains("STDIN:[]|DEPTH:1"), "{invoked}");
}

// ---------- Several reviewers from one call (step 5) ----------

#[test]
fn mcp_consult_takes_one_reviewer_or_several_never_both() {
    let backend = RecordingBackend::default();
    let call =
        |args: Value| mcp_call_tool(&backend, "sgian_consult", &args, &McpSession::new(false));
    assert_eq!(
        call(json!({"reviewers": ["codex", "claude"], "question": "ok?"})).expect("group"),
        json!({ "group_id": "g-1" })
    );
    assert!(
        call(json!({"reviewer": "codex", "reviewers": ["claude", "agy"], "question": "q"}))
            .expect_err("both")
            .contains("not both")
    );
    assert!(call(json!({"question": "q"}))
        .expect_err("neither")
        .contains("'reviewer' (a string) or 'reviewers' is required"));
    assert!(call(json!({"reviewers": "codex", "question": "q"})).is_err());
    assert!(call(json!({"reviewers": ["codex", 3], "question": "q"})).is_err());
    assert_eq!(
        *backend.calls.borrow(),
        [r#"consult-group ["codex", "claude"] "ok?""#]
    );
    // The schema no longer requires 'reviewer', and offers 'reviewers'.
    let tools = crate::mcp::mcp_tools();
    let consult = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "sgian_consult")
        .unwrap();
    assert_eq!(consult["inputSchema"]["required"], json!(["question"]));
    assert_eq!(
        consult["inputSchema"]["properties"]["reviewers"]["minItems"],
        json!(2)
    );
}

#[cfg(unix)]
#[test]
fn several_reviewers_are_started_together_and_read_as_a_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (codex_bin, codex_log) = write_fake_codex(dir.path());
    let (agy_bin, agy_log) = write_fake_agy(dir.path());
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_bin: Some(codex_bin.display().to_string()),
        agent_antigravity_bin: Some(agy_bin.display().to_string()),
        // Claude Code is not installed in this workspace.
        agent_claude_bin: Some(dir.path().join("no-claude").display().to_string()),
        consult_max_running: Some(2),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, dir.path().to_path_buf());
    let client = daemon.client();
    let start =
        |reviewer: &str, reviewers: &[&str], model: Option<&str>| -> Result<Value, String> {
            client.request(DaemonRequest::ConsultStart {
                holder: "asker@test".to_string(),
                reviewer: reviewer.to_string(),
                reviewers: reviewers.iter().map(|name| name.to_string()).collect(),
                question: "Is the retry loop bounded?".to_string(),
                paths: vec![],
                model: model.map(str::to_string),
                pid: None,
            })
        };
    let pane_count = || -> usize {
        let snapshot: Value = client
            .request(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap");
        snapshot["snapshot"]["panes"]
            .as_array()
            .or_else(|| snapshot["panes"].as_array())
            .map(Vec::len)
            .unwrap_or(0)
    };
    let before = pane_count();

    // Refused before anything is started.
    for (reviewer, reviewers, model, needle) in [
        ("codex", &["codex", "agy"][..], None, "not both"),
        ("", &["codex"][..], None, "at least two"),
        ("", &["codex", "codex"][..], None, "listed twice"),
        ("", &["codex", "agy", "claude"][..], None, "at most 2"),
        (
            "",
            &["codex", "agy"][..],
            Some("gpt-x"),
            "'model' cannot be set",
        ),
        ("", &["codex", "gemini"][..], None, "cannot review"),
        ("", &["codex", "claude"][..], None, "'claude' cannot review"),
    ] {
        let error = start(reviewer, reviewers, model).expect_err(needle);
        assert!(error.contains(needle), "{needle}: {error}");
    }
    assert_eq!(pane_count(), before, "a refused group left a pane behind");
    assert!(!codex_log.exists() && !agy_log.exists());

    let group = start("", &["codex", "agy"], None).expect("start group");
    let group_id = group["group_id"].as_str().expect("group id").to_string();
    assert!(group_id.starts_with("g-"));
    let consults = group["consults"].as_array().expect("consults");
    assert_eq!(consults.len(), 2);
    assert_eq!(consults[0]["reviewer"], json!("codex"));
    assert_eq!(consults[0]["enforcement"], json!("sandboxed"));
    assert_eq!(consults[1]["reviewer"], json!("antigravity"));
    assert_eq!(consults[1]["enforcement"], json!("deny-rules"));
    assert_ne!(consults[0]["pane_id"], consults[1]["pane_id"]);

    // The group fills the limit: nothing else starts until it is done.
    let deadline = Instant::now() + Duration::from_secs(20);
    let result = loop {
        let result: Value = client
            .request(DaemonRequest::ConsultResult {
                consult_id: group_id.clone(),
                wait_ms: Some(2_000),
            })
            .expect("group result");
        if result["state"] == json!("finished") {
            break result;
        }
        assert!(Instant::now() < deadline, "group never finished: {result}");
    };
    assert_eq!(result["group_id"], json!(group_id));
    assert_eq!(result["running"], json!(0));
    let answers = result["consults"].as_array().expect("consults");
    assert_eq!(answers[0]["state"], json!("done"));
    assert_eq!(answers[0]["answer"], json!("VERDICT: looks correct"));
    assert_eq!(answers[0]["group_id"], json!(group_id));
    assert_eq!(answers[1]["state"], json!("done"));
    assert_eq!(answers[1]["answer"], json!("VERDICT: off by one"));

    // One member is still readable on its own, and both got the same prompt
    // with nothing of the other's in it.
    let single = wait_consult(&client, consults[0]["consult_id"].as_str().unwrap());
    assert_eq!(single["answer"], json!("VERDICT: looks correct"));
    let agy_seen = fs::read_to_string(&agy_log).expect("agy log");
    assert!(agy_seen.contains("Is the retry loop bounded?"));
    assert!(!agy_seen.contains("looks correct"));

    // Each pane's ledger names the group.
    for consult in consults {
        let records = consult_ledger(&client, consult["pane_id"].as_str().unwrap());
        let begun = records
            .iter()
            .find(|record| record["type"] == json!("consult.started"))
            .expect("consult.started");
        assert_eq!(begun["payload"]["group"], json!(group_id));
        assert_eq!(
            begun["payload"]["question_hash"],
            consult_ledger(&client, consults[0]["pane_id"].as_str().unwrap())
                .iter()
                .find(|record| record["type"] == json!("consult.started"))
                .unwrap()["payload"]["question_hash"]
        );
    }

    let unknown: Result<Value, String> = client.request(DaemonRequest::ConsultResult {
        consult_id: "g-0000".to_string(),
        wait_ms: None,
    });
    assert!(unknown
        .expect_err("unknown group")
        .contains("unknown consultation group"));
}
