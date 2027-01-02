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
  case "$prompt" in *SLOWEXIT*)
    # A CLI that takes a moment to stop when told to.
    trap 'sleep 0.6; printf "exec-gone\n" >> "$LOG"; exit 143' TERM
    ;;
  esac
  case "$prompt" in *HOLD*)
    # Stay in the turn until the test lets go (or 30 s pass).
    tries=0
    while [ ! -e "$LOG.go" ] && [ "$tries" -lt 300 ]; do sleep 0.1; tries=$((tries + 1)); done
    ;;
  esac
  printf '%s\n' '{"type":"thread.started","thread_id":"exec-thread-1"}'
  printf '{"type":"item.completed","item":{"id":"msg_1","type":"agent_message","text":"exec echo: %s"}}\n' "$prompt"
  printf '%s\n' '{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}'
  case "$prompt" in *INHERITED_STDERR*|*INHERITED_BOTH*)
    # A bounded background helper which outlives the primary process.
    (
      if [ "$prompt" = INHERITED_STDERR ]; then exec >/dev/null; fi
      tries=0
      while [ ! -e "$LOG.finish" ] && [ "$tries" -lt 60 ]; do sleep 0.1; tries=$((tries + 1)); done
      printf 'helper-exit\n' >> "$LOG"
    ) </dev/null &
    printf 'parent-exit\n' >> "$LOG"
    ;;
  esac
  case "$prompt" in *DELAY_EXIT*)
    printf 'exec-reported\n' >> "$LOG"
    printf 'fixture-only-provider-text\n' >&2
    printf 'fixture-only-provider-text\n'
    tries=0
    while [ ! -e "$LOG.finish" ] && [ "$tries" -lt 100 ]; do sleep 0.1; tries=$((tries + 1)); done
    printf 'exec-gone\n' >> "$LOG"
    ;;
  esac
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
  *USAGE*)
    # Sparse updates, as Codex sends them: context, then the account's
    # windows, then another quota that is not the account's.
    printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"thr_fake_1","turnId":"turn_1","tokenUsage":{"total":{"totalTokens":9000,"inputTokens":8000,"cachedInputTokens":0,"outputTokens":1000,"reasoningOutputTokens":0},"last":{"totalTokens":51000,"inputTokens":50000,"cachedInputTokens":0,"outputTokens":1000,"reasoningOutputTokens":0},"modelContextWindow":200000}}}'
    printf '%s\n' '{"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":1900000000},"secondary":{"usedPercent":41,"windowDurationMins":10080},"credits":{"hasCredits":true,"balance":"99.00"},"planType":"pro"}}}'
    printf '%s\n' '{"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"other-quota","primary":{"usedPercent":97,"windowDurationMins":300}}}}'
    printf '%s\n' '{"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":13,"windowDurationMins":300,"resetsAt":1900000000}}}}'
    reply "usage reply"
    ;;
  *) reply "codex reply" ;;
  esac
  ;;
*'"method":"turn/steer"'*)
  id="$(printf '%s' "$line" | sed 's/.*"id":"\(sgian-steer-[0-9]*\)".*/\1/')"
  case "$line" in
  *REFUSE*)
    # The turn ends just as the prompt arrives.
    printf '%s\n' '{"method":"turn/completed","params":{"threadId":"thr_fake_1","turn":{"id":"turn_1","status":"completed"}}}'
    printf '%s\n' "{\"id\":\"$id\",\"error\":{\"code\":-32600,\"message\":\"no active turn to steer\"}}"
    ;;
  *)
    printf '%s\n' "{\"id\":\"$id\",\"result\":{\"turnId\":\"turn_1\"}}"
    reply "steered reply"
    ;;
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

    /// Let every `HOLD` turn of the exec fake finish.
    fn release_held_turns(&self) {
        fs::write(format!("{}.go", self.log.display()), "").expect("write gate");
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
pub(super) fn pane_events(client: &DaemonClient, pane_id: &str) -> Vec<Value> {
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
pub(super) fn wait_for_events(
    client: &DaemonClient,
    pane_id: &str,
    kind: &str,
    count: usize,
) -> Vec<Value> {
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
pub(super) fn send(client: &DaemonClient, pane_id: &str, text: &str) {
    client
        .request::<CommandOk>(DaemonRequest::SendAgentMessage {
            lease: AgentLease::default(),
            message_id: None,
            pane_id: pane_id.to_string(),
            text: text.to_string(),
        })
        .expect("send Codex message");
}

#[cfg(unix)]
pub(super) fn texts(events: &[Value]) -> Vec<String> {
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
                lease: AgentLease::default(),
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
            lease: AgentLease::default(),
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
        effective_mode: "manual",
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
        acp: None,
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
            lease: AgentLease::default(),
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
            lease: AgentLease::default(),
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

#[cfg(unix)]
pub(super) fn send_reply(
    client: &DaemonClient,
    pane_id: &str,
    text: &str,
) -> Result<Value, String> {
    client.request::<Value>(DaemonRequest::SendAgentMessage {
        lease: AgentLease::default(),
        message_id: None,
        pane_id: pane_id.to_string(),
        text: text.to_string(),
    })
}

#[cfg(unix)]
pub(super) fn queued(client: &DaemonClient, pane_id: &str) -> Vec<String> {
    client
        .request::<WorkspaceSnapshot>(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap")
        .agent_queues
        .get(pane_id)
        .map(|queue| queue.iter().map(|prompt| prompt.text.clone()).collect())
        .unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn codex_app_server_steers_a_prompt_into_the_running_turn() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HANG here");
    wait_for(|| fake.log().contains(r#""method":"turn/start""#));
    // Poll until the steer is taken: before `turn/started` is read the
    // prompt would be queued instead.
    let mut reply = json!(null);
    for _ in 0..500 {
        reply = send_reply(&client, &pane.id, "also this").expect("send during a turn");
        if reply["steered"] == json!(true) {
            break;
        }
        client
            .request::<CommandOk>(DaemonRequest::RemoveQueuedAgentMessage {
                lease: AgentLease::default(),
                pane_id: pane.id.clone(),
                id: reply["queue_id"].as_str().expect("queue id").to_string(),
            })
            .expect("remove the early prompt");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(reply["steered"], json!(true), "{reply}");

    let events = wait_for_events(&client, &pane.id, "turn_complete", 1);
    assert_eq!(texts(&events), vec!["steered reply"]);
    let prompts: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "user_message")
        .collect();
    assert_eq!(prompts.len(), 2, "{events:?}");
    assert_eq!(prompts[1]["text"], json!("also this"));
    assert_eq!(prompts[1]["steered"], json!(true));
    assert!(prompts[0].get("steered").is_none());
    let log = fake.log();
    assert_eq!(log.matches(r#""method":"turn/start""#).count(), 1, "{log}");
    assert!(log.contains(r#""expectedTurnId":"turn_1""#), "{log}");
    assert!(queued(&client, &pane.id).is_empty());
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_refused_steer_becomes_the_next_turn() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HANG here");
    wait_for(|| fake.log().contains(r#""method":"turn/start""#));
    let mut reply = json!(null);
    for _ in 0..500 {
        reply = send_reply(&client, &pane.id, "REFUSE then run").expect("send during a turn");
        if reply["steered"] == json!(true) {
            break;
        }
        client
            .request::<CommandOk>(DaemonRequest::RemoveQueuedAgentMessage {
                lease: AgentLease::default(),
                pane_id: pane.id.clone(),
                id: reply["queue_id"].as_str().expect("queue id").to_string(),
            })
            .expect("remove the early prompt");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(reply["steered"], json!(true), "{reply}");

    // Codex refused it as the turn ended, so it ran as a turn of its own.
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(texts(&events), vec!["codex reply"]);
    let prompts: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "user_message")
        .collect();
    assert_eq!(prompts.len(), 2, "{events:?}");
    assert_eq!(prompts[1]["text"], json!("REFUSE then run"));
    assert!(prompts[1].get("steered").is_none(), "{events:?}");
    let log = fake.log();
    assert_eq!(log.matches(r#""method":"turn/start""#).count(), 2, "{log}");
    assert!(queued(&client, &pane.id).is_empty());
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn prompts_sent_during_a_turn_queue_in_order_and_can_be_removed() {
    // `broken` puts the pane on `codex exec`: one process a turn, nothing
    // to steer.
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HOLD first");
    let second = send_reply(&client, &pane.id, "second").expect("queue second");
    assert_eq!(second["queued"], json!(true), "{second}");
    let third = send_reply(&client, &pane.id, "third").expect("queue third");
    let fourth = send_reply(&client, &pane.id, "fourth").expect("queue fourth");
    assert_eq!(queued(&client, &pane.id), vec!["second", "third", "fourth"]);

    client
        .request::<CommandOk>(DaemonRequest::RemoveQueuedAgentMessage {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
            id: third["queue_id"].as_str().expect("id").to_string(),
        })
        .expect("remove third");
    assert_eq!(queued(&client, &pane.id), vec!["second", "fourth"]);
    let gone = client
        .request::<CommandOk>(DaemonRequest::RemoveQueuedAgentMessage {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
            id: third["queue_id"].as_str().expect("id").to_string(),
        })
        .expect_err("already removed");
    assert!(gone.contains("queued prompt not found"), "{gone}");
    assert_ne!(fourth["queue_id"], second["queue_id"]);
    fake.release_held_turns();

    let events = wait_for_events(&client, &pane.id, "turn_complete", 3);
    assert_eq!(
        texts(&events),
        vec![
            "exec echo: HOLD first",
            "exec echo: second",
            "exec echo: fourth"
        ]
    );
    // Each prompt enters the conversation when it is sent, not when queued.
    let order: Vec<&str> = events
        .iter()
        .filter(|event| event["kind"] == "user_message" || event["kind"] == "turn_complete")
        .map(|event| event["kind"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        order,
        vec![
            "user_message",
            "turn_complete",
            "user_message",
            "turn_complete",
            "user_message",
            "turn_complete"
        ]
    );
    assert!(queued(&client, &pane.id).is_empty());
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn queued_agent_prompt_does_not_cross_a_lease_generation_change() {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);
    send(&client, &pane.id, "HOLD first");
    let take = || {
        client
            .request::<LeaseInfo>(DaemonRequest::TakeLease {
                pane_id: pane.id.clone(),
                holder: "alice".into(),
                force: false,
                why: None,
            })
            .unwrap()
    };
    let lease = take();
    let waiting = client
        .request::<Value>(DaemonRequest::SendAgentMessage {
            pane_id: pane.id.clone(),
            lease: AgentLease {
                holder: Some("alice".into()),
                generation: None,
            },
            text: "deferred".into(),
            message_id: None,
        })
        .unwrap();
    assert_eq!(waiting["queued"], true);
    client
        .request::<LeaseInfo>(DaemonRequest::ReleaseLease {
            pane_id: pane.id.clone(),
            holder: "alice".into(),
            generation: lease.generation,
            note: "done".into(),
        })
        .unwrap();
    assert_ne!(take().generation, lease.generation);
    fake.release_held_turns();
    wait_for(|| {
        pane_events(&client, &pane.id).iter().any(|event| {
            event["kind"] == "error"
                && event["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("stale lease"))
        })
    });
    assert!(queued(&client, &pane.id).is_empty());
    assert!(!fake.log().contains("exec-prompt deferred"));
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn the_prompt_queue_is_bounded_and_goes_with_the_pane() {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HOLD first");
    for index in 0..AGENT_QUEUE_MAX {
        send_reply(&client, &pane.id, &format!("HOLD waiting {index}")).expect("queue");
    }
    let full = send_reply(&client, &pane.id, "one too many").expect_err("queue is full");
    assert!(full.contains("prompt queue is full"), "{full}");
    assert_eq!(queued(&client, &pane.id).len(), AGENT_QUEUE_MAX);

    // An interrupt ends the turn and leaves the queue: the next one starts.
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
        })
        .expect("interrupt");
    wait_for(|| queued(&client, &pane.id).len() == AGENT_QUEUE_MAX - 1);

    // A restart drops what is still waiting.
    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart");
    assert!(queued(&client, &pane.id).is_empty());
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn a_queued_turn_does_not_wait_for_a_helpers_inherited_stderr() {
    check_inherited_pipes("INHERITED_STDERR");
}

#[cfg(unix)]
#[test]
fn a_queued_turn_does_not_wait_for_a_helper_inheriting_both_pipes() {
    check_inherited_pipes("INHERITED_BOTH");
}

#[cfg(unix)]
fn check_inherited_pipes(prompt: &str) {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);
    send(&client, &pane.id, prompt);
    wait_for(|| fake.log().contains("parent-exit"));
    send_reply(&client, &pane.id, "next").unwrap();
    wait_for(|| fake.log().contains("exec-prompt next"));
    assert!(!fake.log().contains("helper-exit"));
    fs::write(format!("{}.finish", fake.log.display()), "").unwrap();
    wait_for(|| fake.log().contains("helper-exit"));
    wait_for_events(&client, &pane.id, "turn_complete", 2);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn a_completed_turn_retains_ownership_until_its_process_exits() {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);
    send(&client, &pane.id, "DELAY_EXIT");
    wait_for(|| fake.log().contains("exec-reported"));
    let daemon_log = daemon.data_dir.path().join(LOG_FILE);
    wait_for(|| {
        let log = fs::read_to_string(&daemon_log).unwrap_or_default();
        log.contains("agent_line_malformed") && log.contains("agent_stderr")
    });
    assert!(!fs::read_to_string(&daemon_log)
        .unwrap()
        .contains("fixture-only-provider-text"));
    let reply = send_reply(&client, &pane.id, "HOLD second").unwrap();
    assert_eq!(reply["queued"], true);
    assert!(!fake.log().contains("exec-prompt HOLD second"));
    fs::write(format!("{}.finish", fake.log.display()), "").unwrap();
    wait_for(|| fake.log().contains("exec-prompt HOLD second"));
    let log = fake.log();
    assert!(log.find("exec-gone").unwrap() < log.find("exec-prompt HOLD second").unwrap());
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
        })
        .expect("the next process is still interruptible");
    let events = wait_for_events(&client, &pane.id, "turn_complete", 2);
    assert_eq!(
        events
            .iter()
            .rfind(|e| e["kind"] == "turn_complete")
            .unwrap()["subtype"],
        "interrupted"
    );
    daemon.shutdown();
}

#[test]
fn logical_agent_mode_and_transport_stay_fixed_until_restart() {
    for (original, updated) in [("auto", "manual"), ("manual", "auto")] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = TerminalStore::new_for_tests(dir.path().into());
        store.agents_dir = dir.path().into();
        store.agent_config.permission_mode = original.into();
        store.agent_specs.insert(
            "pane-1".into(),
            AgentPaneSpec {
                backend: AgentBackendKind::Codex,
                model: None,
                consult: false,
            },
        );
        let plan = store.plan_agent_spawn("pane-1");
        store.agent_config.permission_mode = updated.into();
        store.commit_logical_agent_session("pane-1", &plan);
        store.agent_config.codex_app_server = true;
        let turn = store.plan_agent_turn("pane-1");
        assert_eq!(turn.backend, AgentBackendKind::Codex);
        assert_eq!(turn.args, plan.args);
        assert_eq!(store.agent_session_modes()["pane-1"], plan.effective_mode);
        assert_eq!(
            is_unattended_mode(Some(turn.effective_mode)),
            original == "auto"
        );
        let next = store.plan_agent_spawn("pane-1");
        assert_eq!(next.backend, AgentBackendKind::CodexAppServer);
        assert_eq!(
            is_unattended_mode(Some(next.effective_mode)),
            updated == "auto"
        );
    }
}

/// The interrupted process can take a moment to go. Until it has, the pane
/// is still in that turn: the next prompt must wait for it, and the old
/// process's end must not free the pane a second time.
#[cfg(unix)]
#[test]
fn an_interrupted_turn_ends_before_the_next_queued_prompt_starts() {
    let fake = FakeCodex::install("broken");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);

    send(&client, &pane.id, "HOLD SLOWEXIT first");
    for index in 0..3 {
        send_reply(&client, &pane.id, &format!("HOLD waiting {index}")).expect("queue");
    }
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
        })
        .expect("interrupt");
    wait_for(|| fake.log().contains("exec-prompt HOLD waiting 0"));
    assert_eq!(queued(&client, &pane.id).len(), 2);
    let log = fake.log();
    let gone = log.find("exec-gone").expect("the first process had gone");
    let next = log
        .find("exec-prompt HOLD waiting 0")
        .expect("next started");
    assert!(gone < next, "the next prompt started early: {log}");

    // One prompt left the queue, not two, and the turn that is running
    // can still be interrupted.
    thread::sleep(Duration::from_millis(300));
    assert_eq!(queued(&client, &pane.id).len(), 2);
    let events = pane_events(&client, &pane.id);
    let ends: Vec<&Value> = events
        .iter()
        .filter(|event| event["kind"] == "turn_complete")
        .collect();
    assert_eq!(ends.len(), 1, "{events:?}");
    assert_eq!(ends[0]["subtype"], json!("interrupted"));
    client
        .request::<CommandOk>(DaemonRequest::InterruptAgent {
            lease: AgentLease::default(),
            pane_id: pane.id.clone(),
        })
        .expect("interrupt the second turn");
    wait_for(|| queued(&client, &pane.id).len() == 1);
    daemon.shutdown();
}

#[cfg(unix)]
#[test]
fn codex_app_server_usage_reaches_the_usage_badge() {
    let fake = FakeCodex::install("ok");
    let (daemon, _cwd) = fake.daemon();
    let client = daemon.client();
    let pane = codex_pane(&client);
    let usage_of = |client: &DaemonClient| -> Option<AgentUsage> {
        let snapshot: WorkspaceSnapshot = client
            .request(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap");
        snapshot.agent_usage.get(&pane.id).cloned()
    };

    // The thread names the model before any turn.
    let usage = usage_of(&client).expect("usage from the handshake");
    assert_eq!(usage.model.as_deref(), Some("fake-gpt"));
    assert_eq!(usage.context_used_percentage, None);
    assert!(usage.updated_at_ms > 0);

    send(&client, &pane.id, "USAGE please");
    wait_for_events(&client, &pane.id, "turn_complete", 1);
    let usage = usage_of(&client).expect("usage after the turn");
    // Each sparse update was merged into the last reading.
    assert_eq!(usage.model.as_deref(), Some("fake-gpt"));
    assert_eq!(usage.context_used_percentage, Some(25));
    assert_eq!(usage.context_window_size, Some(200000));
    assert_eq!(
        usage.five_hour,
        Some(RateLimitWindow {
            used_percentage: 13,
            resets_at: Some(1900000000)
        })
    );
    assert_eq!(
        usage.seven_day,
        Some(RateLimitWindow {
            used_percentage: 41,
            resets_at: None
        })
    );
    // Sgian does not read the balance.
    assert_eq!(usage.total_cost_cents, None);
    // Nothing about usage is written into the conversation.
    let events = pane_events(&client, &pane.id);
    assert_eq!(texts(&events).concat(), "usage reply");

    // Closing the pane drops its reading.
    let after_close: WorkspaceSnapshot = client
        .request(DaemonRequest::ClosePane {
            pane_id: pane.id.clone(),
        })
        .expect("close pane");
    assert!(!after_close.agent_usage.contains_key(&pane.id));
    assert!(usage_of(&client).is_none());
    daemon.shutdown();
}

#[test]
fn codex_usage_readings_fill_the_fields_the_clients_show() {
    use crate::codex_app_server::Usage;
    let mut usage = AgentUsage::default();
    // No window size, no percentage: nothing to show.
    apply_codex_usage(
        &mut usage,
        &Usage::Context {
            used: 5000,
            window: None,
        },
    );
    assert_eq!(usage, AgentUsage::default());
    apply_codex_usage(
        &mut usage,
        &Usage::Context {
            used: 999_999,
            window: Some(1000),
        },
    );
    assert_eq!(usage.context_used_percentage, Some(100));

    let window = |used_percent, window_minutes, secondary| Usage::RateLimit {
        used_percent,
        window_minutes,
        resets_at: Some(-5),
        secondary,
    };
    // A weekly primary (some plans have no five-hour window) is the 7d reading.
    apply_codex_usage(&mut usage, &window(24, Some(10080), false));
    assert_eq!(usage.five_hour, None);
    assert_eq!(
        usage.seven_day,
        Some(RateLimitWindow {
            used_percentage: 24,
            resets_at: None
        })
    );
    // No length: by position.
    apply_codex_usage(&mut usage, &window(7, None, false));
    apply_codex_usage(&mut usage, &window(8, None, true));
    assert_eq!(usage.five_hour.as_ref().map(|w| w.used_percentage), Some(7));
    assert_eq!(usage.seven_day.as_ref().map(|w| w.used_percentage), Some(8));
    // A length the badge has no label for is left out.
    apply_codex_usage(&mut usage, &window(90, Some(1440), false));
    assert_eq!(usage.five_hour.as_ref().map(|w| w.used_percentage), Some(7));
}

/// Steering against the installed Codex. Not run by default (see the other
/// `real_codex` test): `cargo test --lib real_codex -- --ignored --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "runs the installed Codex and uses its quota"]
fn real_codex_app_server_steers_a_running_turn() {
    let cwd = tempfile::tempdir().expect("temp cwd");
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_transport: Some("app-server".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
    let client = daemon.client();
    let pane = codex_pane(&client);
    let wait = |kind: &str| -> Vec<Value> {
        for _ in 0..1800 {
            let events = pane_events(&client, &pane.id);
            if events.iter().any(|event| event["kind"] == kind) {
                return events;
            }
            thread::sleep(Duration::from_millis(100));
        }
        panic!("never saw {kind}: {:?}", pane_events(&client, &pane.id));
    };
    send(
        &client,
        &pane.id,
        "Write the numbers from 1 to 300, one per line, with a short sentence after each.",
    );
    wait("text_delta");
    let reply = send_reply(
        &client,
        &pane.id,
        "Stop counting now. Reply with the single word ZEBRA and nothing else.",
    )
    .expect("send during the turn");
    eprintln!("reply: {reply}");
    assert_eq!(reply["steered"], json!(true), "{reply}");
    let events = wait("turn_complete");
    let said = texts(&events).concat();
    eprintln!("tail: {:?}", &said[said.len().saturating_sub(60)..]);
    assert!(said.contains("ZEBRA"), "the steer was not followed");
    assert!(events
        .iter()
        .any(|event| event["kind"] == "user_message" && event["steered"] == json!(true)));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "turn_complete")
            .count(),
        1,
        "one turn, not two"
    );
    assert!(queued(&client, &pane.id).is_empty());
    daemon.shutdown();
}

/// Usage against the installed Codex. Not run by default (see the other
/// `real_codex` tests): `cargo test --lib real_codex -- --ignored --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "runs the installed Codex and uses its quota"]
fn real_codex_app_server_reports_usage() {
    let cwd = tempfile::tempdir().expect("temp cwd");
    let config = Config {
        shell: Some("/bin/cat".to_string()),
        agent_codex_transport: Some("app-server".to_string()),
        ..Default::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, cwd.path().to_path_buf());
    let client = daemon.client();
    let pane = codex_pane(&client);
    send(&client, &pane.id, "Reply with the single word OK.");
    for _ in 0..1800 {
        if pane_events(&client, &pane.id)
            .iter()
            .any(|event| event["kind"] == "turn_complete")
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    // The readings can trail the end of the turn by a moment.
    thread::sleep(Duration::from_millis(1500));
    let snapshot: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    let usage = snapshot.agent_usage.get(&pane.id).expect("usage reading");
    eprintln!("summary: {}", usage.summary(now_millis() / 1000));
    eprintln!(
        "window: {:?} five_hour: {} seven_day: {}",
        usage.context_window_size,
        usage.five_hour.is_some(),
        usage.seven_day.is_some()
    );
    assert!(usage.model.is_some());
    assert!(usage.context_used_percentage.is_some());
    assert!(usage.five_hour.is_some() || usage.seven_day.is_some());
    assert_eq!(usage.total_cost_cents, None);
    daemon.shutdown();
}
