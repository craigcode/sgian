//! The long-lived Codex backend (`agent_codex_transport = "app-server"`),
//! driven end to end against a fake `codex` that speaks the app-server
//! protocol on stdio and `codex exec` when started that way.

use super::*;

/// `__MODE__` is `ok`, `refuse-resume` (a saved thread cannot be resumed)
/// or `broken` (no thread can be opened, so the pane must fall back).
#[cfg(unix)]
const FAKE_CODEX_SH: &str = r#"#!/bin/sh
LOG="__LOG__"
MODE="__MODE__"
printf 'argv %s\n' "$*" >> "$LOG"
if [ "$1" = "exec" ]; then
  prompt="$(cat)"
  printf 'exec-prompt %s\n' "$prompt" >> "$LOG"
  printf '%s\n' '{"type":"thread.started","thread_id":"exec-thread-1"}'
  printf '{"type":"item.completed","item":{"id":"msg_1","type":"agent_message","text":"exec echo: %s"}}\n' "$prompt"
  printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
  exit 0
fi
thread_ok() {
  printf '%s\n' '{"id":"sgian-thread","result":{"thread":{"id":"thr_fake_1"},"model":"fake-gpt"}}'
  printf '%s\n' '{"method":"thread/started","params":{"thread":{"id":"thr_fake_1"}}}'
}
thread_err() {
  printf '%s\n' '{"id":"sgian-thread","error":{"code":-32600,"message":"no such thread"}}'
}
reply() {
  printf '%s\n' '{"method":"item/started","params":{"item":{"type":"agentMessage","id":"msg_1","text":""},"turnId":"turn_1"}}'
  printf '%s\n' "{\"method\":\"item/agentMessage/delta\",\"params\":{\"itemId\":\"msg_1\",\"delta\":\"$1\",\"turnId\":\"turn_1\"}}"
  printf '%s\n' "{\"method\":\"item/completed\",\"params\":{\"item\":{\"type\":\"agentMessage\",\"id\":\"msg_1\",\"text\":\"$1\"}}}"
  printf '%s\n' '{"method":"turn/completed","params":{"threadId":"thr_fake_1","turn":{"id":"turn_1","status":"completed"}}}'
}
while IFS= read -r line; do
  printf 'stdin %s\n' "$line" >> "$LOG"
  case "$line" in
*'"method":"initialize"'*)
  printf '%s\n' '{"id":"sgian-init","result":{"userAgent":"sgian/0.179.0 (test) unknown"}}'
  ;;
*'"method":"thread/start"'*)
  if [ "$MODE" = "broken" ]; then thread_err; else thread_ok; fi
  ;;
*'"method":"thread/resume"'*)
  if [ "$MODE" = "ok" ]; then thread_ok; else thread_err; fi
  ;;
*'"method":"turn/start"'*)
  printf '%s\n' '{"method":"turn/started","params":{"threadId":"thr_fake_1","turn":{"id":"turn_1","status":"inProgress"}}}'
  case "$line" in
  *HANG*) ;;
  *APPROVE*)
    printf '%s\n' '{"method":"item/started","params":{"item":{"type":"commandExecution","id":"exec-1","command":"touch a.txt","cwd":"/tmp","status":"inProgress"},"turnId":"turn_1"}}'
    printf '%s\n' '{"id":0,"method":"item/commandExecution/requestApproval","params":{"kind":"command","threadId":"thr_fake_1","turnId":"turn_1","itemId":"exec-1","command":"touch a.txt","cwd":"/tmp","reason":"read-only"}}'
    ;;
  *) reply "codex reply" ;;
  esac
  ;;
*'"decision":"accept"'*) reply "ran it" ;;
*'"decision":"decline"'*) reply "skipped it" ;;
*'"method":"turn/interrupt"'*)
  printf '%s\n' '{"method":"turn/completed","params":{"threadId":"thr_fake_1","turn":{"id":"turn_1","status":"interrupted"}}}'
  ;;
  esac
done
exit 0
"#;

#[cfg(unix)]
struct FakeCodex {
    _dir: tempfile::TempDir,
    bin: PathBuf,
    log: PathBuf,
}

#[cfg(unix)]
impl FakeCodex {
    fn install(mode: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temp Codex driver dir");
        let bin = dir.path().join("fake-codex");
        let log = dir.path().join("driver.log");
        let script = FAKE_CODEX_SH
            .replace("__LOG__", &log.to_string_lossy())
            .replace("__MODE__", mode);
        fs::write(&bin, script).expect("write fake Codex driver");
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod fake Codex");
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
        let script = fs::read_to_string(&self.bin).expect("read fake Codex");
        let script = script.replace("MODE=\"ok\"", &format!("MODE=\"{mode}\""));
        fs::write(&self.bin, script).expect("rewrite fake Codex");
    }

    fn daemon(&self) -> (TestDaemon, tempfile::TempDir) {
        let cwd = tempfile::tempdir().expect("temp agent cwd");
        let config = Config {
            shell: Some("/bin/cat".to_string()),
            agent_codex_bin: Some(self.bin.to_string_lossy().to_string()),
            agent_codex_transport: Some("app-server".to_string()),
            ..Default::default()
        };
        let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
        (daemon, cwd)
    }
}

#[cfg(unix)]
fn codex_pane(client: &DaemonClient) -> Pane {
    client
        .request(DaemonRequest::CreateAgentPaneWithSpec {
            cwd: None,
            title: Some("codex".to_string()),
            backend: Some(AgentBackendKind::Codex),
            model: None,
        })
        .expect("create Codex pane")
}

#[cfg(unix)]
fn pane_events(client: &DaemonClient, pane_id: &str) -> Vec<Value> {
    client
        .request::<WorkspaceSnapshot>(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap")
        .agent_events
        .get(pane_id)
        .cloned()
        .unwrap_or_default()
}

/// Wait until the pane's log holds `count` events of `kind`, and return it.
#[cfg(unix)]
fn wait_for_events(client: &DaemonClient, pane_id: &str, kind: &str, count: usize) -> Vec<Value> {
    for _ in 0..500 {
        let events = pane_events(client, pane_id);
        if events.iter().filter(|event| event["kind"] == kind).count() >= count {
            return events;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "never saw {count} {kind} event(s): {:?}",
        pane_events(client, pane_id)
    );
}

#[cfg(unix)]
fn send(client: &DaemonClient, pane_id: &str, text: &str) {
    client
        .request::<CommandOk>(DaemonRequest::SendAgentMessage {
            message_id: None,
            pane_id: pane_id.to_string(),
            text: text.to_string(),
        })
        .expect("send Codex message");
}

#[cfg(unix)]
fn texts(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["kind"] == "text_delta")
        .filter_map(|event| event["text"].as_str().map(str::to_string))
        .collect()
}

#[cfg(unix)]
#[test]
fn codex_app_server_pane_opens_a_thread_and_streams_turns() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    // The thread is open before the pane exists for the client.
    let events = pane_events(&client, &pane.id);
    let session = events
        .iter()
        .find(|event| event["kind"] == "session")
        .expect("session event");
    assert_eq!(session["session_id"], json!("thr_fake_1"));
    assert_eq!(session["model"], json!("fake-gpt"));

    let log = fake.log();
    assert!(log.contains("argv app-server"), "{log}");
    assert!(log.contains(r#""method":"initialize""#), "{log}");
    assert!(log.contains(r#""method":"initialized""#), "{log}");
    // Manual mode: read-only, and Codex asks before anything else.
    assert!(log.contains(r#""approvalPolicy":"on-request""#), "{log}");
    assert!(log.contains(r#""sandbox":"read-only""#), "{log}");

    // Two turns on the one process.
    send(&client, &pane.id, "first");
    wait_for_events(&client, &pane.id, "turn_complete", 1);
    send(&client, &pane.id, "second");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["codex reply", "codex reply"]);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "session")
            .count(),
        1
    );
    let log = fake.log();
    assert_eq!(log.matches("argv ").count(), 1, "one process: {log}");
    assert_eq!(log.matches(r#""method":"turn/start""#).count(), 2, "{log}");
    assert!(log.contains(r#""threadId":"thr_fake_1""#), "{log}");

    // The pane's spec stays plain Codex: the transport is not persisted.
    let snapshot: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    assert_eq!(
        snapshot.agent_specs[&pane.id].backend,
        AgentBackendKind::Codex
    );
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_approvals_are_answered_per_action() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    for (round, allow, said) in [(1, true, "ran it"), (2, false, "skipped it")] {
        send(&client, &pane.id, "APPROVE this");
        let events = wait_for_events(&client, &pane.id, "permission_request", round);
        let request = events
            .iter()
            .rfind(|event| event["kind"] == "permission_request")
            .expect("permission request");
        let request_id = request["request_id"].as_str().expect("request id");
        client
            .request::<CommandOk>(DaemonRequest::AgentApproval {
                pane_id: pane.id.clone(),
                request_id: request_id.to_string(),
                allow,
                message: None,
            })
            .expect("answer approval");
        let events = wait_for_events(&client, &pane.id, "turn_complete", round);
        assert_eq!(texts(&events).last().map(String::as_str), Some(said));
    }
    let log = fake.log();
    // The reply carries Codex's own numeric id and no session-wide grant.
    assert!(
        log.contains(r#"stdin {"id":0,"result":{"decision":"accept"}}"#),
        "{log}"
    );
    assert!(
        log.contains(r#"stdin {"id":0,"result":{"decision":"decline"}}"#),
        "{log}"
    );
    assert!(!log.contains("acceptForSession"), "{log}");
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_interrupt_ends_the_turn_and_keeps_the_process() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HANG here");
    // The interrupt needs the turn id, which arrives with `turn/started`.
    let mut interrupted = false;
    for _ in 0..500 {
        if client
            .request::<CommandOk>(DaemonRequest::InterruptAgent {
                pane_id: pane.id.clone(),
            })
            .is_ok()
        {
            interrupted = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(interrupted, "interrupt was never accepted");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    let done = events
        .iter()
        .find(|event| event["kind"] == "turn_complete")
        .expect("turn_complete");
    assert_eq!(done["subtype"], json!("interrupted"));
    assert!(fake
        .log()
        .contains(r#""params":{"threadId":"thr_fake_1","turnId":"turn_1"}"#));

    // Same process, next prompt.
    send(&client, &pane.id, "again");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["codex reply"]);
    assert_eq!(fake.log().matches("argv ").count(), 1);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_interrupt_declines_an_open_approval() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "APPROVE this");
    wait_for_events(&client, &pane.id, "permission_request", 1);
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            pane_id: pane.id.clone(),
        })
        .expect("interrupt");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    let resolved = events
        .iter()
        .find(|event| event["kind"] == "permission_resolved")
        .expect("permission_resolved");
    assert_eq!(resolved["behavior"], json!("deny"));
    assert_eq!(resolved["reason"], json!("interrupted"));
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_restart_resumes_the_thread() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);
    assert!(!fake.log().contains("thread/resume"));

    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart Codex pane");
    let log = fake.log();
    assert_eq!(log.matches("argv app-server").count(), 2, "{log}");
    assert!(log.contains(r#""method":"thread/resume""#), "{log}");
    assert!(log.contains(r#""threadId":"thr_fake_1""#), "{log}");
    send(&client, &pane.id, "after restart");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    assert_eq!(texts(&events), vec!["codex reply"]);

    // A thread Codex no longer has: a new one, on the same connection,
    // and the pane says so.
    fake.set_mode("refuse-resume");
    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart Codex pane again");
    let events = pane_events(&client, &pane.id);
    assert!(
        events.iter().any(|event| event["kind"] == "error"
            && event["message"]
                .as_str()
                .is_some_and(|message| message.contains("could not resume"))),
        "{events:?}"
    );
    let log = fake.log();
    assert_eq!(log.matches("argv app-server").count(), 3, "{log}");
    assert!(!log.contains("argv exec"), "{log}");
    send(&client, &pane.id, "on the new thread");
    wait_for_events(&client, &pane.id, "turn_complete", 2);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_that_cannot_open_a_thread_falls_back_to_exec() {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    let events = pane_events(&client, &pane.id);
    assert!(
        events.iter().any(|event| event["kind"] == "error"
            && event["message"]
                .as_str()
                .is_some_and(|message| message.contains("using codex exec instead")
                    && message.contains("no such thread"))),
        "{events:?}"
    );

    send(&client, &pane.id, "hello");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    assert_eq!(texts(&events), vec!["exec echo: hello"]);
    // The pane stays on exec: the app-server is not tried again per turn.
    send(&client, &pane.id, "again");
    wait_for_events(&client, &pane.id, "turn_complete", 2);
    let log = fake.log();
    assert_eq!(log.matches("argv app-server").count(), 1, "{log}");
    assert_eq!(log.matches("argv exec").count(), 2, "{log}");
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_that_never_answers_times_out() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let bin = dir.path().join("silent-codex");
    fs::write(&bin, "#!/bin/sh\nexec sleep 30\n").expect("write silent Codex");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("chmod");
    let plan = AgentSpawnPlan {
        backend: AgentBackendKind::CodexAppServer,
        bin: AgentBinPlan::Direct(bin.to_string_lossy().to_string()),
        args: vec!["app-server".to_string()],
        env: HashMap::new(),
        scrub_env: Vec::new(),
        cwd: dir.path().to_path_buf(),
        command_str: "codex app-server".to_string(),
        cwd_str: dir.path().to_string_lossy().to_string(),
        initial_input: Some(r#"{"id":"sgian-init","method":"initialize"}"#.to_string()),
        codex_fresh_thread: None,
    };
    let prepared = execute_agent_spawn(&plan).expect("spawn silent Codex");
    let started = Instant::now();
    let result = codex_app_server_handshake(prepared, None, Duration::from_millis(300));
    let reason = result.err().expect("handshake must fail");
    assert!(reason.contains("did not answer"), "{reason}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn codex_transport_setting_is_validated_and_defaults_to_exec() {
    let config = Config::default();
    assert!(
        !config.agent_config().codex_app_server || std::env::var(SGIAN_CODEX_TRANSPORT_ENV).is_ok()
    );
    let chosen = Config {
        agent_codex_transport: Some("app-server".to_string()),
        ..Default::default()
    };
    assert!(chosen.validate().is_ok());
    assert!(chosen.agent_config().codex_app_server);
    let exec = Config {
        agent_codex_transport: Some("exec".to_string()),
        ..Default::default()
    };
    assert!(!exec.agent_config().codex_app_server);
    let wrong = Config {
        agent_codex_transport: Some("websocket".to_string()),
        ..Default::default()
    };
    let error = wrong.validate().expect_err("unknown transport");
    assert!(error.contains("agent_codex_transport"), "{error}");
}

#[cfg(unix)]
#[test]
fn codex_consult_reviewers_stay_on_exec() {
    let mut store = TerminalStore::new_for_tests(PathBuf::from("/tmp/sgian-codex-transport"));
    store.agent_config.codex_app_server = true;
    store.agent_specs.insert(
        "pane-1".to_string(),
        AgentPaneSpec {
            backend: AgentBackendKind::Codex,
            model: None,
            consult: false,
        },
    );
    store.agent_specs.insert(
        "pane-2".to_string(),
        AgentPaneSpec {
            backend: AgentBackendKind::Codex,
            model: None,
            consult: true,
        },
    );
    let plan = store.plan_agent_spawn("pane-1");
    assert_eq!(plan.backend, AgentBackendKind::CodexAppServer);
    assert_eq!(plan.args, vec!["app-server"]);
    assert!(plan.initial_input.is_some());
    let reviewer = store.plan_agent_spawn("pane-2");
    assert_eq!(reviewer.backend, AgentBackendKind::Codex);
    assert_eq!(reviewer.args.first().map(String::as_str), Some("exec"));
    // Wire and disk only ever name the provider.
    assert_eq!(AgentBackendKind::CodexAppServer.as_str(), "codex");
}

/// The same path against the installed Codex. Not run by default: it needs
/// a signed-in `codex` on PATH and spends a little of that account's quota.
/// `cargo test --lib real_codex -- --ignored --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "runs the installed Codex and uses its quota"]
fn real_codex_app_server_turn_approval_resume_and_interrupt() {
    let cwd = tempfile::tempdir().expect("temp cwd");
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_transport: Some("app-server".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
    let client = daemon.client();
    let pane = codex_pane(&client);
    let wait = |kind: &str, count: usize| -> Vec<Value> {
        for _ in 0..1800 {
            let events = pane_events(&client, &pane.id);
            if events.iter().filter(|event| event["kind"] == kind).count() >= count {
                return events;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "never saw {count} {kind}: {:?}",
            pane_events(&client, &pane.id)
        );
    };
    let events = pane_events(&client, &pane.id);
    let kinds = |events: &[Value]| -> Vec<String> {
        events
            .iter()
            .map(|event| event["kind"].as_str().unwrap_or("?").to_string())
            .collect()
    };
    eprintln!("after create: {:?}", kinds(&events));
    assert!(
        events.iter().any(|event| event["kind"] == "session"),
        "no thread (fell back?): {events:?}"
    );

    send(
        &client,
        &pane.id,
        "Reply with exactly this one word and nothing else: PLOVER",
    );
    let events = wait("turn_complete", 1);
    eprintln!("turn 1: {:?} {:?}", kinds(&events), texts(&events));
    assert!(texts(&events).concat().contains("PLOVER"));

    send(
        &client,
        &pane.id,
        "Run the shell command `touch probe.txt` in the current directory. Do nothing else.",
    );
    let events = wait("permission_request", 1);
    let request = events
        .iter()
        .find(|event| event["kind"] == "permission_request")
        .expect("request");
    eprintln!("approval: {request}");
    client
        .request::<CommandOk>(DaemonRequest::AgentApproval {
            pane_id: pane.id.clone(),
            request_id: request["request_id"].as_str().expect("id").to_string(),
            allow: false,
            message: None,
        })
        .expect("decline");
    let events = wait("turn_complete", 2);
    eprintln!("turn 2: {:?}", kinds(&events));
    assert!(
        !cwd.path().join("probe.txt").exists(),
        "declined command ran"
    );

    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart");
    let events = pane_events(&client, &pane.id);
    eprintln!("after restart: {:?}", kinds(&events));
    send(
        &client,
        &pane.id,
        "What one word did you reply with in your first answer of this conversation? Reply with only that word.",
    );
    // The conversation log outlives the restart: this is the third turn.
    let events = wait("turn_complete", 3);
    let resumed = events
        .iter()
        .rposition(|event| event["kind"] == "session")
        .expect("second session event");
    eprintln!("turn 3: {:?}", texts(&events[resumed..]));
    assert!(
        texts(&events[resumed..]).concat().contains("PLOVER"),
        "thread not resumed"
    );

    send(
        &client,
        &pane.id,
        "Write the numbers from 1 to 400, one per line, with a short sentence after each.",
    );
    wait("text_delta", texts(&events).len() + 1);
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            pane_id: pane.id.clone(),
        })
        .expect("interrupt");
    let events = wait("turn_complete", 4);
    let last = events
        .iter()
        .rfind(|event| event["kind"] == "turn_complete")
        .expect("turn_complete");
    eprintln!("turn 4: {last}");
    assert_eq!(last["subtype"], json!("interrupted"));
    daemon.shutdown();
}
