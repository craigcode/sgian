use super::*;
use crate::program_status::{parse_report, ProgramReport, ProgramState, PROBE_REPLY};

// ----- OSC 7501 program status -----

fn report(body: &str) -> Vec<u8> {
    format!("\x1b]7501;{body}\x1b\\").into_bytes()
}

fn b64(text: &str) -> String {
    crate::ssm::base64_encode(text.as_bytes())
}

fn parsed(body: &str) -> Option<ProgramReport> {
    parse_report(&[body.as_bytes()])
}

#[test]
fn program_status_parses_the_spec_example() {
    let body = "state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/";
    let Some(ProgramReport::Set { id, record }) = parsed(body) else {
        panic!("expected a report");
    };
    assert_eq!(id, None);
    assert_eq!(record.state, ProgramState::Blocked);
    assert_eq!(record.kind.as_deref(), Some("permission"));
    assert_eq!(record.app.as_deref(), Some("terraform"));
    assert_eq!(
        record.msg.as_deref(),
        Some("Apply 3 to add, 1 to change, 0 to destroy?")
    );
}

#[test]
fn program_status_follows_the_pair_rules() {
    // Malformed pairs are skipped, unknown keys ignored, the last value wins,
    // whitespace is trimmed, and padding is optional.
    let Some(ProgramReport::Set { record, .. }) =
        parsed(" state = idle :junk:=x:future=1:state=working:msg=aGk ")
    else {
        panic!("expected a report");
    };
    assert_eq!(record.state, ProgramState::Working);
    assert_eq!(record.msg.as_deref(), Some("hi"));
    // `kind` only counts with `blocked`, and unknown kinds are absent.
    let Some(ProgramReport::Set { record, .. }) = parsed("state=working:kind=permission") else {
        panic!("expected a report");
    };
    assert_eq!(record.kind, None);
    let Some(ProgramReport::Set { record, .. }) = parsed("state=blocked:kind=telepathy") else {
        panic!("expected a report");
    };
    assert_eq!(record.kind, None);
    // A bad `app` is absent, not fatal.
    let Some(ProgramReport::Set { record, .. }) =
        parsed(&format!("state=idle:app={}", "a".repeat(33)))
    else {
        panic!("expected a report");
    };
    assert_eq!(record.app, None);
}

#[test]
fn program_status_refuses_bad_reports_whole() {
    // No state, an unknown state, and a bad id are ignored.
    assert_eq!(parsed("app=x"), None);
    assert_eq!(parsed("state=sleeping"), None);
    assert_eq!(parsed("state=idle:id=a//b"), None);
    assert_eq!(parsed(&format!("state=idle:id={}", "a".repeat(33))), None);
    assert_eq!(parsed("state=idle:id=a/b/c/d/e/f/g/h/i"), None);
    // Control characters in decoded text, bad base64, and broken limits.
    assert_eq!(
        parsed(&format!("state=done:msg={}", b64("two\nlines"))),
        None
    );
    assert_eq!(parsed("state=done:msg=a"), None);
    assert_eq!(
        parsed(&format!("state=done:msg={}", b64(&"x".repeat(2049)))),
        None
    );
    assert_eq!(
        parsed(&format!("state=done:title={}", b64(&"x".repeat(193)))),
        None
    );
    assert_eq!(parsed(&format!("state=done:{}=1", "k".repeat(17))), None);
    // A body the terminal parser split on `;` is not a valid report.
    assert_eq!(parse_report(&[b"state=idle", b"x"]), None);
    assert_eq!(parsed("?"), Some(ProgramReport::Probe));
}

#[test]
fn program_status_records_add_up_to_pane_attention() {
    use crate::program_status::ProgramRecords;
    let mut records = ProgramRecords::default();
    let apply = |records: &mut ProgramRecords, body: &str| {
        records.apply(parsed(body).expect("valid report"));
    };
    assert_eq!(records.summary(), None);
    apply(&mut records, "state=working:app=deploy");
    apply(&mut records, "state=blocked:kind=permission:id=eu-west");
    let summary = records.summary().expect("summary");
    assert_eq!(summary.attention, AgentAttention::NeedsInput);
    assert_eq!(summary.app.as_deref(), Some("deploy"));
    assert_eq!(records.blocked_kind().as_deref(), Some("permission"));

    // Clearing an id takes its children with it.
    apply(&mut records, "state=working:id=eu-west/db");
    apply(&mut records, "state=clear:id=eu-west");
    assert_eq!(
        records.summary().expect("summary").attention,
        AgentAttention::Working
    );

    // A prompt or an exit drops working and blocked, keeps done.
    apply(&mut records, "state=done:id=us-east");
    records.drop_transient();
    assert_eq!(
        records.summary().expect("summary").attention,
        AgentAttention::Idle
    );
    apply(&mut records, "state=clear");
    assert!(records.is_empty());
}

#[test]
fn program_status_records_are_capped() {
    use crate::program_status::ProgramRecords;
    let mut records = ProgramRecords::default();
    records.apply(parsed("state=blocked:id=first").expect("valid"));
    for n in 0..64 {
        records.apply(parsed(&format!("state=idle:id=r{n}")).expect("valid"));
    }
    // The least recently updated record made room.
    assert_eq!(
        records.summary().expect("summary").attention,
        AgentAttention::Idle
    );
}

#[test]
fn program_status_drives_a_plain_shell_pane() {
    let router = OutputRouter::new(std::env::temp_dir());
    router.ensure_model("pane-1", 80, 24);
    router.feed_model("pane-1", b"user@host:~$ ./deploy\r\n");
    assert_eq!(router.agent_state("pane-1").agent, None);

    let working = report(&format!("state=working:app=deploy:msg={}", b64("Pushing")));
    assert!(!router.feed_model("pane-1", &working));
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent.as_deref(), Some("deploy"));
    assert_eq!(info.attention, Some(AgentAttention::Working));

    // A report split across two reads still lands.
    let blocked = report("state=blocked:kind=permission:app=deploy");
    let (head, tail) = blocked.split_at(9);
    router.feed_model("pane-1", head);
    router.feed_model("pane-1", tail);
    assert_eq!(
        router.agent_state("pane-1").attention,
        Some(AgentAttention::NeedsInput)
    );

    // The next shell prompt (OSC 133 A) ends a working or blocked record,
    // handing the pane back to the screen heuristic.
    router.feed_model("pane-1", b"\x1b]133;A\x07user@host:~$ ");
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent, None);
    assert_eq!(info.attention, None);
}

#[test]
fn program_status_outranks_the_screen_and_keeps_detected_names() {
    let router = OutputRouter::new(std::env::temp_dir());
    router.ensure_model("pane-1", 80, 24);
    router.feed_model("pane-1", CLAUDE_IDLE_SCREEN.as_bytes());
    assert_eq!(
        router.agent_state("pane-1").agent.as_deref(),
        Some("claude")
    );

    router.feed_model(
        "pane-1",
        &report("state=blocked:kind=question:app=claude-code"),
    );
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent.as_deref(), Some("claude"));
    assert_eq!(info.attention, Some(AgentAttention::NeedsInput));

    // A working screen does not override the program's own report.
    agent_unthrottle(&router, "pane-1");
    router.feed_model("pane-1", CLAUDE_WORKING_SCREEN.as_bytes());
    assert_eq!(
        router.agent_state("pane-1").attention,
        Some(AgentAttention::NeedsInput)
    );

    // Once the program clears its records, the screen decides again.
    router.feed_model("pane-1", &report("state=clear"));
    agent_unthrottle(&router, "pane-1");
    router.feed_model("pane-1", CLAUDE_WORKING_SCREEN.as_bytes());
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent.as_deref(), Some("claude"));
    assert_eq!(info.attention, Some(AgentAttention::Working));
}

#[test]
fn program_status_ends_with_the_process_and_resets_on_respawn() {
    let router = OutputRouter::new(std::env::temp_dir());
    router.ensure_model("pane-1", 80, 24);
    router.feed_model("pane-1", &report("state=working"));
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent.as_deref(), Some("program"));
    assert_eq!(info.attention, Some(AgentAttention::Working));

    router.clear_agent_attention("pane-1");
    assert_eq!(router.agent_state("pane-1").attention, None);
    // Output from a finished process changes nothing.
    router.feed_model("pane-1", &report("state=blocked"));
    assert_eq!(router.agent_state("pane-1").attention, None);

    router.ensure_model("pane-1", 80, 24);
    let info = router.agent_state("pane-1");
    assert_eq!(info.agent, None);
    assert_eq!(info.attention, None);
}

#[test]
fn program_status_probe_is_reported_for_a_reply() {
    let router = OutputRouter::new(std::env::temp_dir());
    router.ensure_model("pane-1", 80, 24);
    assert!(router.feed_model("pane-1", b"\x1b]7501;?\x1b\\\x1b[c"));
    assert_eq!(router.agent_state("pane-1").attention, None);
    assert!(PROBE_REPLY.starts_with(b"\x1b]7501;?:states=idle,working,done,blocked,error"));
}

#[cfg(unix)]
#[test]
fn program_status_probe_gets_a_reply_from_a_live_pane() {
    let mut store = sh_terminal_store("/tmp");
    store.spawn_pane("pane-1").expect("spawn");
    // Raw mode so the reply, which has no newline, reaches `dd` at once.
    store
        .write_to_pane(
            "pane-1",
            "stty raw -echo; printf '\\033]7501;?\\033\\\\'; r=$(dd bs=1 count=12 2>/dev/null | cat -v); stty sane; echo \"got:$r\"\n",
        )
        .expect("write");
    let mut screen = String::new();
    for _ in 0..500 {
        if let Some(model) = store.router.model_handle("pane-1") {
            screen = model_screen_text(&model.lock().expect("model"));
        }
        if screen.contains("got:^[]7501;?:sta") {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        screen.contains("got:^[]7501;?:sta"),
        "no reply on screen:\n{screen}"
    );
    store.close_pane("pane-1");
}

#[test]
fn program_status_foreground_watch_counts_only_a_hand_back() {
    use crate::program_status::ForegroundWatch;
    let mut watch = ForegroundWatch::default();
    // The shell in front all along (its own printf): no prompt.
    assert!(!watch.observe(100, Some(100)));
    assert!(!watch.observe(100, None));
    // A job takes the terminal, then hands it back: one prompt.
    assert!(!watch.observe(100, Some(200)));
    assert!(!watch.observe(100, Some(200)));
    assert!(!watch.observe(100, None));
    assert!(watch.observe(100, Some(100)));
    assert!(!watch.observe(100, Some(100)));
}

#[cfg(unix)]
fn wait_for_attention(
    store: &TerminalStore,
    want: Option<AgentAttention>,
) -> Option<AgentAttention> {
    let mut seen = None;
    for _ in 0..500 {
        seen = store.router.agent_state("pane-1").attention;
        if seen == want {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    seen
}

#[cfg(unix)]
#[test]
fn program_status_a_finished_job_leaves_no_stale_badge() {
    // `sh` sends no OSC 133 prompt mark, so only the shell taking the
    // terminal back can end the job's blocked record.
    let mut store = sh_terminal_store("/tmp");
    store.spawn_pane("pane-1").expect("spawn");
    store
        .write_to_pane(
            "pane-1",
            "sh -c 'printf \"\\033]7501;state=blocked:kind=permission\\033\\\\\\\\\"; sleep 0.3'\n",
        )
        .expect("write");
    assert_eq!(
        wait_for_attention(&store, Some(AgentAttention::NeedsInput)),
        Some(AgentAttention::NeedsInput)
    );
    assert_eq!(wait_for_attention(&store, None), None);
    store.close_pane("pane-1");
}

#[cfg(unix)]
#[test]
fn program_status_the_shell_can_report_for_itself() {
    let mut store = sh_terminal_store("/tmp");
    store.spawn_pane("pane-1").expect("spawn");
    store
        .write_to_pane(
            "pane-1",
            "printf '\\033]7501;state=working\\033\\\\'; echo one\n",
        )
        .expect("write");
    assert_eq!(
        wait_for_attention(&store, Some(AgentAttention::Working)),
        Some(AgentAttention::Working)
    );
    store.write_to_pane("pane-1", "echo two\n").expect("write");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        store.router.agent_state("pane-1").attention,
        Some(AgentAttention::Working)
    );
    store.close_pane("pane-1");
}

#[test]
fn program_status_reads_progress_as_the_spec_says() {
    let progress = |body: &str| match parsed(body) {
        Some(ProgramReport::Set { record, .. }) => record.progress,
        other => panic!("expected a report for {body:?}, got {other:?}"),
    };
    assert_eq!(progress("state=working:progress=40"), Some(40));
    assert_eq!(progress("state=working:progress=0"), Some(0));
    assert_eq!(progress("state=blocked:progress=100"), Some(100));
    // Absent means indeterminate.
    assert_eq!(progress("state=working"), None);
    // Anything else is treated as absent; the report itself still stands.
    for bad in ["101", "-1", "4.5", "40%", "", "1000", "abc", "+5"] {
        assert_eq!(progress(&format!("state=working:progress={bad}")), None);
    }
    // Only `working` and `blocked` carry it.
    for state in ["idle", "done", "error"] {
        assert_eq!(progress(&format!("state={state}:progress=50")), None);
    }
}

#[test]
fn program_status_note_is_the_record_that_decides() {
    use crate::program_status::ProgramRecords;
    let mut records = ProgramRecords::default();
    assert_eq!(records.note(), None);
    let set = |records: &mut ProgramRecords, body: &str| {
        records.apply(parsed(body).expect("report"));
    };
    set(
        &mut records,
        &format!("id=build:state=working:msg={}", b64("Compiling")),
    );
    set(&mut records, "id=lint:state=done");
    // A newer done record does not outrank an older working one.
    let note = records.note().expect("note");
    assert_eq!(note.state, "working");
    assert_eq!(note.msg.as_deref(), Some("Compiling"));

    set(
        &mut records,
        &format!(
            "id=deploy:state=blocked:kind=permission:title={}:msg={}",
            b64("Deploy"),
            b64("Apply 3 changes?")
        ),
    );
    let note = records.note().expect("note");
    assert_eq!(note.state, "blocked");
    assert_eq!(note.kind.as_deref(), Some("permission"));
    assert_eq!(note.title.as_deref(), Some("Deploy"));
    assert_eq!(note.msg.as_deref(), Some("Apply 3 changes?"));

    // With the transient records gone, the newest remaining one speaks.
    records.drop_transient();
    let note = records.note().expect("note");
    assert_eq!(note.state, "done");
    assert_eq!(note.msg, None);
}

#[test]
fn program_status_reaches_clients_with_each_new_message() {
    fn next_event(reader: &mut BufReader<TransportStream>) -> DaemonEvent {
        let mut line = String::new();
        reader.read_line(&mut line).expect("event should arrive");
        serde_json::from_str(&line).expect("event should deserialize")
    }
    let dir = tempfile::tempdir().expect("temp dir");
    let server = DaemonServer::with_config(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Config::default(),
    )
    .expect("daemon server should start");
    server.router.ensure_model("pane-1", 80, 24);
    let (client_stream, server_stream) = test_transport_pair().expect("transport pair");
    server
        .router
        .add_subscriber(server_stream, 1)
        .expect("subscribe");
    client_stream
        .set_read_timeout(Some(Duration::from_millis(300)))
        .expect("set read timeout");
    let mut reader = BufReader::new(client_stream);
    let status_of = |event: DaemonEvent| match event {
        DaemonEvent::AgentState {
            attention, status, ..
        } => (attention, status.and_then(|note| note.msg)),
        other => panic!("unexpected event {other:?}"),
    };

    let step = |msg: &str| report(&format!("state=working:app=build:msg={}", b64(msg)));
    server.router.feed_model("pane-1", &step("Step 1"));
    assert_eq!(
        status_of(next_event(&mut reader)),
        (Some(AgentAttention::Working), Some("Step 1".to_string()))
    );
    // Same attention, new message: clients still hear about it.
    server.router.feed_model("pane-1", &step("Step 2"));
    assert_eq!(
        status_of(next_event(&mut reader)),
        (Some(AgentAttention::Working), Some("Step 2".to_string()))
    );
    // The same report again changes nothing and sends nothing.
    server.router.feed_model("pane-1", &step("Step 2"));
    let mut line = String::new();
    assert!(
        reader.read_line(&mut line).is_err() || line.is_empty(),
        "unexpected event: {line}"
    );

    // The bootstrap map carries the same note.
    let states = server.router.agent_states();
    let note = states["pane-1"].status.clone().expect("status");
    assert_eq!(note.state, "working");
    assert_eq!(note.msg.as_deref(), Some("Step 2"));
    let wire = serde_json::to_value(&states["pane-1"]).expect("serialize");
    assert_eq!(wire["status"], json!({"state": "working", "msg": "Step 2"}));

    // Progress alone changing is news too, and goes on the wire.
    server.router.feed_model(
        "pane-1",
        &report(&format!(
            "state=working:app=build:progress=40:msg={}",
            b64("Step 2")
        )),
    );
    match next_event(&mut reader) {
        DaemonEvent::AgentState { status, .. } => {
            assert_eq!(status.and_then(|note| note.progress), Some(40));
        }
        other => panic!("unexpected event {other:?}"),
    }
    let wire = serde_json::to_value(&server.router.agent_states()["pane-1"]).expect("serialize");
    assert_eq!(
        wire["status"],
        json!({"state": "working", "msg": "Step 2", "progress": 40})
    );

    // Once the records go, so does the note.
    server.router.feed_model("pane-1", b"\x1b]133;A\x07$ ");
    let (attention, msg) = status_of(next_event(&mut reader));
    assert_eq!((attention, msg), (None, None));
    assert!(server.router.agent_state("pane-1").status.is_none());
}

#[test]
fn program_status_a_full_reset_removes_every_record() {
    let dir = tempfile::tempdir().expect("temp dir");
    let server = DaemonServer::with_config(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Config::default(),
    )
    .expect("daemon server should start");
    let router = &server.router;
    router.ensure_model("pane-1", 80, 24);
    let state = |router: &OutputRouter| {
        let info = router.agent_state("pane-1");
        (info.attention, info.status.map(|note| note.state))
    };

    // Done and error survive a prompt, but not a full reset.
    router.feed_model("pane-1", &report("id=a:state=done"));
    router.feed_model("pane-1", &report("id=b:state=error"));
    assert_eq!(
        state(router),
        (Some(AgentAttention::Idle), Some("error".to_string()))
    );
    router.feed_model("pane-1", b"\x1bc");
    assert_eq!(state(router), (None, None));

    // Order inside one chunk counts: a report after the reset stands.
    let mut chunk = report("state=blocked");
    chunk.extend_from_slice(b"text\x1bc");
    chunk.extend_from_slice(&report("state=working"));
    router.feed_model("pane-1", &chunk);
    assert_eq!(
        state(router),
        (Some(AgentAttention::Working), Some("working".to_string()))
    );

    // A reset split across two chunks still counts.
    router.feed_model("pane-1", b"bye\x1b");
    router.feed_model("pane-1", b"c$ ");
    assert_eq!(state(router), (None, None));

    // A soft reset (DECSTR) and look-alikes do not clear records.
    router.feed_model("pane-1", &report("state=working"));
    router.feed_model("pane-1", b"\x1b[!p\x1b(c\x1b[c");
    assert_eq!(
        state(router),
        (Some(AgentAttention::Working), Some("working".to_string()))
    );

    // A probe before a reset in the same chunk still gets its reply.
    let mut chunk = report("?");
    chunk.extend_from_slice(b"\x1bc");
    assert!(router.feed_model("pane-1", &chunk));
    assert_eq!(state(router), (None, None));
}

#[test]
fn program_status_many_resets_in_one_chunk_stay_bounded() {
    let dir = tempfile::tempdir().expect("temp dir");
    let server = DaemonServer::with_config(
        dir.path().to_path_buf(),
        dir.path().to_path_buf(),
        Config::default(),
    )
    .expect("daemon server should start");
    let router = &server.router;
    router.ensure_model("pane-1", 80, 24);
    let mut chunk = Vec::new();
    for _ in 0..500 {
        chunk.extend_from_slice(&report("state=working"));
        chunk.extend_from_slice(b"\x1bc");
    }
    chunk.extend_from_slice(&report("state=blocked:kind=question"));
    router.feed_model("pane-1", &chunk);
    let info = router.agent_state("pane-1");
    assert_eq!(info.attention, Some(AgentAttention::NeedsInput));
    assert_eq!(
        info.status.and_then(|note| note.kind).as_deref(),
        Some("question")
    );
}
