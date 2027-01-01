//! Antigravity over ACP (`agent_antigravity_transport = "acp"`), driven end
//! to end against a fake `agy` that speaks ACP on stdio when started as
//! `agy acp` and the print path otherwise.

// The helpers, like every test that uses them, exist on unix only.
#[cfg(unix)]
use super::codex_backend::{pane_events, queued, send, send_reply, texts, wait_for_events};
use super::*;

/// `__MODE__` is `ok`, `refuse-resume` (a saved session is unknown),
/// `broken` (no session can be opened) or `not-acp` (the `initialize`
/// answer is not ACP); the last two make the pane fall back.
#[cfg(unix)]
const FAKE_AGY_SH: &str = r#"#!/bin/sh
LOG="__LOG__"
MODE="__MODE__"
printf 'argv %s\n' "$*" >> "$LOG"
if [ "$1" != "acp" ]; then
  printf '%s\n' '{"event":"init","conversation_id":"print-conv-1"}'
  printf '%s\n' '{"event":"step_update","step_update":{"step_type":"agent_response","state":"DONE","text_delta":"print reply"}}'
  printf '%s\n' '{"event":"result","result":{"status":"SUCCESS"}}'
  exit 0
fi
SID="acp-sess-1"
update() {
  printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":%s}}\n' "$SID" "$1"
}
done_turn() {
  printf '{"jsonrpc":"2.0","id":"%s","result":{"stopReason":"%s"}}\n' "$pid" "$1"
}
reply() {
  update "{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"},\"messageId\":\"step-1\"}"
  done_turn end_turn
}
session_ok() {
  printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-session","result":{"sessionId":"acp-sess-1","models":{"availableModels":[{"modelId":"fake-model","name":"Fake"},{"modelId":"other-model","name":"Other"}],"currentModelId":"fake-model"},"modes":{"currentModeId":"default","availableModes":[{"id":"default"},{"id":"accept-edits"},{"id":"auto"},{"id":"plan"}]}}}'
}
session_err() {
  printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-session","error":{"code":-32002,"message":"Session not found"}}'
}
pid=""
while IFS= read -r line; do
  printf 'stdin %s\n' "$line" >> "$LOG"
  case "$line" in
*'"method":"initialize"'*)
  if [ "$MODE" = "not-acp" ]; then
    printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-init","result":{"hello":"world"}}'
  else
    printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-init","result":{"protocolVersion":1,"agentInfo":{"name":"Fake ACP","version":"0.0.1"},"agentCapabilities":{"loadSession":true,"sessionCapabilities":{"resume":{}}},"authMethods":[{"id":"oauth-personal"}]}}'
  fi
  ;;
*'"method":"session/new"'*)
  if [ "$MODE" = "broken" ]; then session_err; else session_ok; fi
  ;;
*'"method":"session/resume"'*)
  if [ "$MODE" = "ok" ]; then
    printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-session","result":{}}'
  else
    session_err
  fi
  ;;
*'"method":"session/set_mode"'*)
  printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-mode","result":{}}'
  ;;
*'"method":"session/set_model"'*)
  printf '%s\n' '{"jsonrpc":"2.0","id":"sgian-model","result":{}}'
  ;;
*'"method":"session/prompt"'*)
  pid="$(printf '%s' "$line" | sed 's/.*"id":"\(sgian-prompt-[0-9]*\)".*/\1/')"
  case "$line" in
  *HANG*) ;;
  *APPROVE*)
    update '{"sessionUpdate":"tool_call","toolCallId":"tc-1","status":"pending","kind":"edit","title":"Write a.txt"}'
    printf '{"jsonrpc":"2.0","id":"1","method":"session/request_permission","params":{"sessionId":"%s","toolCall":{"toolCallId":"tc-1","kind":"edit","title":"Write a.txt","content":[{"type":"diff","path":"a.txt","newText":"hi"}]},"options":[{"optionId":"allow","kind":"allow_once","name":"Allow"},{"optionId":"deny","kind":"reject_once","name":"Deny"}]}}\n' "$SID"
    ;;
  *USAGE*)
    update '{"sessionUpdate":"usage_update","used":50000,"size":200000}'
    reply "usage reply"
    ;;
  *) reply "acp reply" ;;
  esac
  ;;
*'"optionId":"allow"'*)
  update '{"sessionUpdate":"tool_call_update","toolCallId":"tc-1","status":"completed"}'
  reply "wrote it"
  ;;
*'"optionId":"deny"'*)
  update '{"sessionUpdate":"tool_call_update","toolCallId":"tc-1","status":"failed"}'
  reply "skipped it"
  ;;
*'"method":"session/cancel"'*)
  done_turn cancelled
  ;;
  esac
done
exit 0
"#;

#[cfg(unix)]
struct FakeAgy {
    _dir: tempfile::TempDir,
    bin: PathBuf,
    log: PathBuf,
}

#[cfg(unix)]
impl FakeAgy {
    fn install(mode: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temp agy driver dir");
        let bin = dir.path().join("fake-agy");
        let log = dir.path().join("driver.log");
        let script = FAKE_AGY_SH
            .replace("__LOG__", &log.to_string_lossy())
            .replace("__MODE__", mode);
        fs::write(&bin, script).expect("write fake agy driver");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake agy");
        Self {
            _dir: dir,
            bin,
            log,
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn set_mode(&self, mode: &str) {
        let script = fs::read_to_string(&self.bin).expect("read fake agy");
        let script = script.replace("MODE=\"ok\"", &format!("MODE=\"{mode}\""));
        fs::write(&self.bin, script).expect("rewrite fake agy");
    }

    fn config(&self) -> Config {
        Config {
            shell: Some("/bin/cat".to_string()),
            agent_antigravity_bin: Some(self.bin.to_string_lossy().to_string()),
            agent_antigravity_transport: Some("acp".to_string()),
            ..Default::default()
        }
    }

    fn daemon_with(&self, config: Config) -> (TestDaemon, tempfile::TempDir) {
        let cwd = tempfile::tempdir().expect("temp agent cwd");
        let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
        (daemon, cwd)
    }

    fn daemon(&self) -> (TestDaemon, tempfile::TempDir) {
        self.daemon_with(self.config())
    }
}

#[cfg(unix)]
fn agy_pane_with_model(client: &DaemonClient, model: Option<&str>) -> Pane {
    client
        .request(DaemonRequest::CreateAgentPaneWithSpec {
            cwd: None,
            title: Some("antigravity".to_string()),
            backend: Some(AgentBackendKind::Antigravity),
            model: model.map(str::to_string),
        })
        .expect("create Antigravity pane")
}

#[cfg(unix)]
fn agy_pane(client: &DaemonClient) -> Pane {
    agy_pane_with_model(client, None)
}

#[cfg(unix)]
fn interrupt(client: &DaemonClient, pane_id: &str) -> Result<CommandOk, String> {
    client.request::<CommandOk>(DaemonRequest::InterruptAgent {
        lease: AgentLease::default(),
        pane_id: pane_id.to_string(),
    })
}

#[cfg(unix)]
fn has_notice(events: &[Value], needle: &str) -> bool {
    events.iter().any(|event| {
        event["kind"] == "error"
            && event["message"]
                .as_str()
                .is_some_and(|message| message.contains(needle))
    })
}

#[cfg(unix)]
#[test]
fn acp_pane_opens_a_session_and_streams_turns() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);

    // The session is open before the pane exists for the client.
    let events = pane_events(&client, &pane.id);
    let session = events
        .iter()
        .find(|event| event["kind"] == "session")
        .expect("session event");
    assert_eq!(session["session_id"], json!("acp-sess-1"));
    assert_eq!(session["model"], json!("fake-model"));

    let log = fake.log();
    // Telemetry off, permissions kept, and nothing else in argv.
    assert!(log.contains("argv acp --disable-telemetry\n"), "{log}");
    // Sgian offers the agent no file or terminal methods and no MCP servers.
    assert!(log.contains(r#""readTextFile":false"#), "{log}");
    assert!(log.contains(r#""writeTextFile":false"#), "{log}");
    assert!(log.contains(r#""terminal":false"#), "{log}");
    assert!(log.contains(r#""mcpServers":[]"#), "{log}");
    // Sign-in is the person's own: never driven from here.
    assert!(!log.contains("authenticate"), "{log}");
    // Manual mode leaves the agent in its own default mode and model.
    assert!(!log.contains("session/set_mode"), "{log}");
    assert!(!log.contains("session/set_model"), "{log}");

    // Two turns on the one process.
    send(&client, &pane.id, "first");
    wait_for_events(&client, &pane.id, "turn_complete", 1);
    send(&client, &pane.id, "second");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["acp reply", "acp reply"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "session")
            .count(),
        1
    );
    let log = fake.log();
    assert_eq!(log.matches("argv ").count(), 1, "one process: {log}");
    assert_eq!(
        log.matches(r#""method":"session/prompt""#).count(),
        2,
        "{log}"
    );
    assert!(log.contains(r#""sessionId":"acp-sess-1""#), "{log}");

    // The pane's spec stays plain Antigravity: the transport is not persisted.
    let snapshot: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    assert_eq!(
        snapshot.agent_specs[&pane.id].backend,
        AgentBackendKind::Antigravity
    );
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_pane_sets_the_mode_and_model_it_was_asked_for() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon_with(Config {
        agent_permission_mode: Some("acceptEdits".to_string()),
        ..fake.config()
    });
    let client = daemon.client();
    let pane = agy_pane_with_model(&client, Some("other-model"));
    wait_for(|| fake.log().contains("session/set_model"));
    let log = fake.log();
    assert!(log.contains(r#""modeId":"accept-edits""#), "{log}");
    assert!(log.contains(r#""modelId":"other-model""#), "{log}");
    assert!(!log.contains("--dangerously-skip-permissions"), "{log}");
    let events = pane_events(&client, &pane.id);
    let session = events
        .iter()
        .find(|event| event["kind"] == "session")
        .expect("session event");
    assert_eq!(session["model"], json!("other-model"));
    send(&client, &pane.id, "hello");
    wait_for_events(&client, &pane.id, "turn_complete", 1);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_pane_skips_permissions_only_in_a_mode_that_says_so() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon_with(Config {
        agent_permission_mode: Some("bypassPermissions".to_string()),
        ..fake.config()
    });
    let client = daemon.client();
    agy_pane(&client);
    let log = fake.log();
    assert!(
        log.contains("argv acp --disable-telemetry --dangerously-skip-permissions\n"),
        "{log}"
    );
    assert!(!log.contains("session/set_mode"), "{log}");
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_approvals_are_answered_per_action() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);

    for (round, allow, said) in [(1, true, "wrote it"), (2, false, "skipped it")] {
        send(&client, &pane.id, "APPROVE this");
        let events = wait_for_events(&client, &pane.id, "permission_request", round);
        let request = events
            .iter()
            .rfind(|event| event["kind"] == "permission_request")
            .expect("permission request");
        assert_eq!(request["tool_name"], json!("edit"));
        let request_id = request["request_id"].as_str().expect("request id");
        client
            .request::<CommandOk>(DaemonRequest::AgentApproval {
                lease: AgentLease::default(),
                pane_id: pane.id.clone(),
                request_id: request_id.to_string(),
                allow,
                message: None,
            })
            .expect("answer approval");
        let events = wait_for_events(&client, &pane.id, "turn_complete", round);
        assert_eq!(texts(&events).last().map(String::as_str), Some(said));
    }
    let events = pane_events(&client, &pane.id);
    let results: Vec<bool> = events
        .iter()
        .filter(|event| event["kind"] == "tool_result")
        .map(|event| event["is_error"] == json!(true))
        .collect();
    assert_eq!(results, vec![false, true], "{events:?}");
    let log = fake.log();
    // The reply carries the agent's own id and the once-only option.
    assert!(
        log.contains(
            r#"stdin {"id":"1","jsonrpc":"2.0","result":{"outcome":{"optionId":"allow","outcome":"selected"}}}"#
        ),
        "{log}"
    );
    assert!(
        log.contains(
            r#"stdin {"id":"1","jsonrpc":"2.0","result":{"outcome":{"optionId":"deny","outcome":"selected"}}}"#
        ),
        "{log}"
    );
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_interrupt_ends_the_turn_and_keeps_the_process() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);

    // Nothing to interrupt yet.
    assert!(interrupt(&client, &pane.id).is_err());

    send(&client, &pane.id, "HANG here");
    interrupt(&client, &pane.id).expect("interrupt");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    let done = events
        .iter()
        .find(|event| event["kind"] == "turn_complete")
        .expect("turn_complete");
    assert_eq!(done["subtype"], json!("interrupted"));
    assert!(fake.log().contains(
        r#"stdin {"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"acp-sess-1"}}"#
    ));

    // Same process, next prompt.
    send(&client, &pane.id, "again");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["acp reply"]);
    assert_eq!(fake.log().matches("argv ").count(), 1);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_interrupt_cancels_an_open_approval_first() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);

    send(&client, &pane.id, "APPROVE this");
    wait_for_events(&client, &pane.id, "permission_request", 1);
    interrupt(&client, &pane.id).expect("interrupt");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    let resolved = events
        .iter()
        .find(|event| event["kind"] == "permission_resolved")
        .expect("permission_resolved");
    assert_eq!(resolved["behavior"], json!("deny"));
    assert_eq!(resolved["reason"], json!("interrupted"));
    let log = fake.log();
    let answered = log
        .find(r#"stdin {"id":"1","jsonrpc":"2.0","result":{"outcome":{"outcome":"cancelled"}}}"#)
        .expect("the approval is answered as cancelled");
    let cancelled = log.find("session/cancel").expect("session/cancel");
    assert!(answered < cancelled, "{log}");
    // Answered once: the reader does not answer it again when it wakes.
    assert_eq!(log.matches(r#"stdin {"id":"1""#).count(), 1, "{log}");
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_prompt_sent_during_a_turn_waits_in_the_queue() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);

    send(&client, &pane.id, "HANG here");
    // ACP cannot add to a running turn: the prompt is queued, not steered.
    let reply = send_reply(&client, &pane.id, "next").expect("send during a turn");
    assert_eq!(reply["queued"], json!(true), "{reply}");
    assert_eq!(queued(&client, &pane.id), vec!["next".to_string()]);
    assert_eq!(
        fake.log().matches(r#""method":"session/prompt""#).count(),
        1
    );

    interrupt(&client, &pane.id).expect("interrupt");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["acp reply"]);
    assert!(queued(&client, &pane.id).is_empty());
    assert_eq!(
        fake.log().matches(r#""method":"session/prompt""#).count(),
        2
    );
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_restart_resumes_the_session() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);
    assert!(!fake.log().contains("session/resume"));

    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart Antigravity pane");
    let log = fake.log();
    assert_eq!(log.matches("argv acp").count(), 2, "{log}");
    assert!(log.contains(r#""method":"session/resume""#), "{log}");
    // Resumed without replay, not loaded.
    assert!(!log.contains("session/load"), "{log}");
    assert_eq!(log.matches(r#""method":"session/new""#).count(), 1, "{log}");
    send(&client, &pane.id, "after restart");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    assert_eq!(texts(&events), vec!["acp reply"]);

    // A session the agent no longer has: a new one, on the same
    // connection, and the pane says so.
    fake.set_mode("refuse-resume");
    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart Antigravity pane again");
    let events = pane_events(&client, &pane.id);
    assert!(has_notice(&events, "could not resume"), "{events:?}");
    let log = fake.log();
    assert_eq!(log.matches("argv acp").count(), 3, "{log}");
    assert_eq!(log.matches("argv ").count(), 3, "no print fallback: {log}");
    assert_eq!(log.matches(r#""method":"session/new""#).count(), 2, "{log}");
    send(&client, &pane.id, "on the new session");
    wait_for_events(&client, &pane.id, "turn_complete", 2);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn acp_agent_that_cannot_open_a_session_falls_back_to_print() {
    for (mode, why) in [
        ("broken", "Session not found"),
        ("not-acp", "not an ACP initialize result"),
    ] {
        let fake = FakeAgy::install(mode);
        let (daemon, _cwd) = fake.daemon();
        let client = daemon.client();
        let pane = agy_pane(&client);

        let events = pane_events(&client, &pane.id);
        assert!(
            has_notice(&events, "using its print mode instead") && has_notice(&events, why),
            "{mode}: {events:?}"
        );

        send(&client, &pane.id, "hello");
        let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
        assert_eq!(texts(&events), vec!["print reply"]);
        // The pane stays on the print path: ACP is not tried again per turn.
        send(&client, &pane.id, "again");
        wait_for_events(&client, &pane.id, "turn_complete", 2);
        let log = fake.log();
        assert_eq!(log.matches("argv acp").count(), 1, "{mode}: {log}");
        assert_eq!(
            log.matches("argv --output-format stream-json").count(),
            2,
            "{mode}: {log}"
        );
        assert!(log.contains("-p=hello"), "{mode}: {log}");
        daemon.shutdown();
    }
}

#[cfg(unix)]
#[test]
fn acp_agent_that_never_answers_times_out() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("silent-agy");
    fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").expect("write silent agy");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    let session = crate::acp::Session::new(crate::acp::SessionOptions {
        cwd: dir.path(),
        model: None,
        permission_mode: "manual",
        resume_session_id: None,
    });
    let plan = AgentSpawnPlan {
        effective_mode: "manual",
        backend: AgentBackendKind::AntigravityAcp,
        bin: AgentBinPlan::Direct(bin.to_string_lossy().to_string()),
        args: vec!["acp".to_string()],
        env: HashMap::new(),
        scrub_env: Vec::new(),
        cwd: dir.path().to_path_buf(),
        command_str: "agy acp".to_string(),
        cwd_str: dir.path().to_string_lossy().to_string(),
        initial_input: Some(session.initialize_line("0.0.0")),
        codex_fresh_thread: None,
        acp: None,
    };
    let prepared = execute_agent_spawn(&plan).expect("spawn silent agy");
    let started = Instant::now();
    let result = acp_handshake(prepared, session, Duration::from_millis(300));
    let reason = result.err().expect("handshake must fail");
    assert!(reason.contains("did not answer"), "{reason}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[test]
fn acp_usage_reaches_the_usage_badge() {
    let fake = FakeAgy::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = agy_pane(&client);
    let usage_of = |client: &DaemonClient| -> Option<AgentUsage> {
        let snapshot: WorkspaceSnapshot = client
            .request(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap");
        snapshot.agent_usage.get(&pane.id).cloned()
    };

    // The session names the model before any turn.
    let usage = usage_of(&client).expect("usage from the handshake");
    assert_eq!(usage.model.as_deref(), Some("fake-model"));
    assert_eq!(usage.context_used_percentage, None);

    send(&client, &pane.id, "USAGE please");
    wait_for_events(&client, &pane.id, "turn_complete", 1);
    let usage = usage_of(&client).expect("usage after the turn");
    assert_eq!(usage.model.as_deref(), Some("fake-model"));
    assert_eq!(usage.context_used_percentage, Some(25));
    assert_eq!(usage.context_window_size, Some(200000));
    // ACP reports no rate limits.
    assert_eq!(usage.five_hour, None);
    assert_eq!(usage.seven_day, None);
    // Nothing about usage is written into the conversation.
    assert_eq!(
        texts(&pane_events(&client, &pane.id)).concat(),
        "usage reply"
    );
    daemon.shutdown();
}

/// Opens a session with the installed Antigravity under the person's own
/// sign-in. Sends no prompt, so no model turn is used.
/// `cargo test --lib real_antigravity -- --ignored --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "runs the installed Antigravity"]
fn real_antigravity_acp_opens_and_resumes_a_session() {
    let cwd = tempfile::tempdir().expect("temp cwd");
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_antigravity_transport: Some("acp".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
    let client = daemon.client();
    let pane = agy_pane(&client);
    let events = pane_events(&client, &pane.id);
    println!("{events:#?}");
    assert!(!has_notice(&events, "print mode instead"), "{events:?}");
    let session_id = events
        .iter()
        .find(|event| event["kind"] == "session")
        .and_then(|event| event["session_id"].as_str())
        .expect("session event")
        .to_string();

    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart");
    let events = pane_events(&client, &pane.id);
    println!("{events:#?}");
    let resumed: Vec<&str> = events
        .iter()
        .filter(|event| event["kind"] == "session")
        .filter_map(|event| event["session_id"].as_str())
        .collect();
    println!("first {session_id}, sessions after restart {resumed:?}");
    assert!(!has_notice(&events, "print mode instead"), "{events:?}");
    daemon.shutdown();
}

#[test]
fn antigravity_transport_setting_is_validated_and_defaults_to_print() {
    let config = Config::default();
    assert!(
        !config.agent_config().antigravity_acp
            || std::env::var(SGIAN_ANTIGRAVITY_TRANSPORT_ENV).is_ok()
    );
    let chosen = Config {
        agent_antigravity_transport: Some("acp".to_string()),
        ..Default::default()
    };
    assert!(chosen.validate().is_ok());
    assert!(chosen.agent_config().antigravity_acp);
    let print = Config {
        agent_antigravity_transport: Some("print".to_string()),
        ..Default::default()
    };
    assert!(print.validate().is_ok());
    assert!(!print.agent_config().antigravity_acp);
    let bad = Config {
        agent_antigravity_transport: Some("websocket".to_string()),
        ..Default::default()
    };
    let error = bad.validate().expect_err("unknown transport is refused");
    assert!(error.contains("agent_antigravity_transport"), "{error}");
}

#[test]
fn antigravity_acp_is_a_transport_and_never_a_spec() {
    assert_eq!(AgentBackendKind::AntigravityAcp.as_str(), "antigravity");
    assert_eq!(
        AgentBackendKind::parse("antigravity"),
        Some(AgentBackendKind::Antigravity)
    );
    let adapter = AgentBackendKind::AntigravityAcp.adapter();
    assert!(!adapter.per_turn_process);
    assert_eq!(adapter.default_bin, "agy");
}
