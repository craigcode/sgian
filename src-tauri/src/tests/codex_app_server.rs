use crate::codex_app_server::{
    approval_reply, codex_version, handshake, policy, request_key, spawn_args, Incoming,
    RequestKind, Response, Session, ThreadOptions, TurnChange, Usage,
};
use serde_json::{json, Value};
use std::path::Path;

// ----- Codex app-server protocol -----
//
// Message shapes follow Codex 0.179.0 (its generated schema and a live
// handshake, turn and approval). The ids here are made up.

const THREAD: &str = "01a2b300-0000-7000-8000-000000000001";
const TURN: &str = "01a2b300-0000-7000-8000-000000000002";

fn options<'a>(mode: &'a str, resume: Option<&'a str>) -> ThreadOptions<'a> {
    ThreadOptions {
        cwd: Path::new("/work/repo"),
        model: Some("gpt-test"),
        permission_mode: mode,
        resume_thread_id: resume,
    }
}

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("each handshake line is JSON"))
        .collect()
}

/// A session whose thread has started and, optionally, whose turn is running.
fn session(turn_running: bool) -> Session {
    let mut session = Session::default();
    session.interpret(&json!({
        "id": "sgian-thread",
        "result": {"thread": {"id": THREAD}, "model": "gpt-test"},
    }));
    if turn_running {
        session.interpret(&json!({
            "method": "turn/started",
            "params": {"threadId": THREAD, "turn": {"id": TURN, "status": "inProgress"}},
        }));
    }
    session
}

fn kinds(incoming: &Incoming) -> Vec<&str> {
    incoming
        .events
        .iter()
        .map(|event| event["kind"].as_str().unwrap_or(""))
        .collect()
}

#[test]
fn codex_app_server_spawns_plain_stdio_without_analytics() {
    assert_eq!(spawn_args(), vec!["app-server".to_string()]);
}

#[test]
fn codex_app_server_modes_ask_by_default_and_never_bypass_unasked() {
    let of = |mode: &str| {
        let policy = policy(mode);
        (policy.sandbox, policy.approval)
    };
    // The default and anything unknown: read freely, ask before writing.
    assert_eq!(of("manual"), ("read-only", "on-request"));
    assert_eq!(of(""), ("read-only", "on-request"));
    assert_eq!(of("something-new"), ("read-only", "on-request"));
    assert_eq!(of("plan"), ("read-only", "never"));
    assert_eq!(of("acceptEdits"), ("workspace-write", "on-request"));
    assert_eq!(of("auto"), ("workspace-write", "never"));
    assert_eq!(of("dontAsk"), ("workspace-write", "never"));
    for chosen in ["bypassPermissions", "bypass", "yolo", "danger-full-access"] {
        assert_eq!(of(chosen), ("danger-full-access", "never"));
    }
}

#[test]
fn codex_app_server_handshake_is_three_lines_written_together() {
    let sent = lines(&handshake("1.2.3", options("manual", None)));
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["method"], "initialize");
    assert_eq!(
        sent[0]["params"]["clientInfo"],
        json!({"name": "sgian", "title": "Sgian", "version": "1.2.3"})
    );
    // A notification has no id.
    assert_eq!(sent[1], json!({"method": "initialized"}));
    assert_eq!(sent[2]["method"], "thread/start");
    assert_eq!(
        sent[2]["params"],
        json!({
            "cwd": "/work/repo",
            "approvalPolicy": "on-request",
            "sandbox": "read-only",
            "model": "gpt-test",
        })
    );
}

#[test]
fn codex_app_server_handshake_resumes_a_saved_thread() {
    let sent = lines(&handshake("1.2.3", options("acceptEdits", Some(THREAD))));
    assert_eq!(sent[2]["method"], "thread/resume");
    assert_eq!(sent[2]["params"]["threadId"], THREAD);
    assert_eq!(sent[2]["params"]["sandbox"], "workspace-write");

    // An id that is not a plain token is not sent; a new thread starts.
    let sent = lines(&handshake("1.2.3", options("manual", Some("--evil\nid"))));
    assert_eq!(sent[2]["method"], "thread/start");
    assert!(sent[2]["params"].get("threadId").is_none());

    // Nor is a model that is not a plain token.
    let mut odd = options("manual", None);
    odd.model = Some("gpt test; rm");
    let sent = lines(&handshake("1.2.3", odd));
    assert!(sent[2]["params"].get("model").is_none());
}

#[test]
fn codex_app_server_reads_the_handshake_answers() {
    let mut session = Session::default();
    assert_eq!(session.thread_id(), None);
    // No thread yet: nothing can be sent.
    assert_eq!(session.turn_start(1, "hi", None), None);

    let incoming = session.interpret(&json!({
        "id": "sgian-init",
        "result": {"userAgent": "sgian/0.179.0 (Mac OS 26.0; arm64) unknown", "codexHome": "/x"},
    }));
    assert_eq!(incoming.codex_version.as_deref(), Some("0.179.0"));
    assert_eq!(
        incoming.response,
        Some(Response {
            kind: RequestKind::Initialize,
            error: None
        })
    );

    let incoming = session.interpret(&json!({
        "id": "sgian-thread",
        "result": {"thread": {"id": THREAD, "ephemeral": false}, "model": "gpt-test"},
    }));
    assert_eq!(
        incoming.events,
        vec![json!({"kind": "session", "session_id": THREAD, "model": "gpt-test"})]
    );
    assert_eq!(session.thread_id(), Some(THREAD));

    // The notification that follows adds nothing: one session event only.
    let incoming = session.interpret(&json!({
        "method": "thread/started",
        "params": {"thread": {"id": THREAD}},
    }));
    assert_eq!(incoming, Incoming::default());
}

#[test]
fn codex_app_server_reports_a_refused_or_unusable_thread() {
    let mut session = Session::default();
    let incoming = session.interpret(&json!({
        "id": "sgian-thread",
        "error": {"code": -32600, "message": "thread not found"},
    }));
    assert_eq!(
        incoming.response,
        Some(Response {
            kind: RequestKind::Thread,
            error: Some("thread not found".to_string()),
        })
    );
    assert!(incoming.events.is_empty());

    // A thread id that is not a plain token is never stored.
    let incoming = session.interpret(&json!({
        "id": "sgian-thread",
        "result": {"thread": {"id": "bad id\n--flag"}},
    }));
    assert!(incoming
        .response
        .is_some_and(|response| response.error.is_some()));
    assert_eq!(session.thread_id(), None);
}

#[test]
fn codex_app_server_reads_the_version_from_the_user_agent() {
    assert_eq!(
        codex_version("sgian/0.179.0 (Mac OS 26.0; arm64)"),
        Some("0.179.0")
    );
    assert_eq!(codex_version("sgian/1.0.0-beta.2"), Some("1.0.0-beta.2"));
    assert_eq!(codex_version("no-slash"), None);
    assert_eq!(codex_version("sgian/ (x)"), None);
    assert_eq!(codex_version("sgian/1.0\u{1b}[31m rest"), None);
}

#[test]
fn codex_app_server_starts_steers_and_interrupts_a_turn() {
    let mut session = session(false);
    assert_eq!(
        session.turn_start(7, "Fix the test", Some("m-1")),
        Some(json!({
            "id": "sgian-turn-7",
            "method": "turn/start",
            "params": {
                "threadId": THREAD,
                "input": [{"type": "text", "text": "Fix the test"}],
                "clientUserMessageId": "m-1",
            },
        }))
    );
    // Nothing to steer or interrupt until a turn runs.
    assert_eq!(session.turn_steer(8, "also this", None), None);
    assert_eq!(session.turn_interrupt(9), None);

    // The response and the notification both name the turn; it starts once.
    let incoming = session.interpret(&json!({
        "id": "sgian-turn-7",
        "result": {"turn": {"id": TURN, "status": "inProgress"}},
    }));
    assert_eq!(incoming.turn, Some(TurnChange::Started(TURN.to_string())));
    let incoming = session.interpret(&json!({
        "method": "turn/started",
        "params": {"threadId": THREAD, "turn": {"id": TURN}},
    }));
    assert_eq!(incoming.turn, None);
    assert_eq!(session.turn_id(), Some(TURN));

    assert_eq!(
        session.turn_steer(8, "also this", None),
        Some(json!({
            "id": "sgian-steer-8",
            "method": "turn/steer",
            "params": {
                "threadId": THREAD,
                "expectedTurnId": TURN,
                "input": [{"type": "text", "text": "also this"}],
            },
        }))
    );
    assert_eq!(
        session.turn_interrupt(9),
        Some(json!({
            "id": "sgian-interrupt-9",
            "method": "turn/interrupt",
            "params": {"threadId": THREAD, "turnId": TURN},
        }))
    );

    // A steer Codex refuses (the turn had just ended) is reported as such.
    let incoming = session.interpret(&json!({
        "id": "sgian-steer-8",
        "error": {"code": -32600, "message": "no active turn"},
    }));
    assert_eq!(
        incoming.response,
        Some(Response {
            kind: RequestKind::Steer,
            error: Some("no active turn".to_string()),
        })
    );
}

#[test]
fn codex_app_server_streams_a_message_once() {
    let mut session = session(true);
    let started = session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {"type": "agentMessage", "id": "msg_1", "text": ""}, "turnId": TURN},
    }));
    assert_eq!(kinds(&started), vec!["message_start"]);
    for delta in ["Hel", "lo"] {
        let incoming = session.interpret(&json!({
            "method": "item/agentMessage/delta",
            "params": {"itemId": "msg_1", "delta": delta, "turnId": TURN},
        }));
        assert_eq!(
            incoming.events,
            vec![json!({"kind": "text_delta", "text": delta})]
        );
    }
    // The text arrived as deltas, so completion does not repeat it.
    let completed = session.interpret(&json!({
        "method": "item/completed",
        "params": {"item": {"type": "agentMessage", "id": "msg_1", "text": "Hello"}},
    }));
    assert_eq!(kinds(&completed), vec!["message_complete"]);

    // A message with no deltas is sent whole.
    session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {"type": "agentMessage", "id": "msg_2", "text": ""}},
    }));
    let completed = session.interpret(&json!({
        "method": "item/completed",
        "params": {"item": {"type": "agentMessage", "id": "msg_2", "text": "Done"}},
    }));
    assert_eq!(
        completed.events,
        vec![
            json!({"kind": "text_delta", "text": "Done"}),
            json!({"kind": "message_complete"}),
        ]
    );

    // The prompt's own item is not echoed.
    let echoed = session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {"type": "userMessage", "id": "u1", "content": []}},
    }));
    assert!(echoed.events.is_empty());
}

#[test]
fn codex_app_server_maps_tools_to_use_and_result() {
    let mut session = session(true);
    let started = session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {
            "type": "commandExecution", "id": "exec-1",
            "command": "/bin/zsh -lc 'ls'", "status": "inProgress",
        }},
    }));
    assert_eq!(
        started.events,
        vec![json!({
            "kind": "tool_use", "id": "exec-1", "name": "command_execution",
            "input": {"command": "/bin/zsh -lc 'ls'"},
        })]
    );
    let result = |session: &mut Session, item: Value| {
        session
            .interpret(&json!({"method": "item/completed", "params": {"item": item}}))
            .events
    };
    assert_eq!(
        result(
            &mut session,
            json!({
                "type": "commandExecution", "id": "exec-1", "status": "completed",
                "exitCode": 0, "aggregatedOutput": "a\nb\n",
            })
        ),
        vec![json!({
            "kind": "tool_result", "tool_use_id": "exec-1", "content": "a\nb\n", "is_error": false,
        })]
    );
    // A non-zero exit and a declined command are both errors.
    let failed = result(
        &mut session,
        json!({
            "type": "commandExecution", "id": "exec-2", "status": "completed", "exitCode": 2,
        }),
    );
    assert_eq!(failed[0]["is_error"], true);
    let declined = result(
        &mut session,
        json!({
            "type": "commandExecution", "id": "exec-3", "status": "declined",
        }),
    );
    assert_eq!(declined[0]["is_error"], true);

    let mcp = session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {
            "type": "mcpToolCall", "id": "mcp-1", "server": "docs", "tool": "search",
            "arguments": {"q": "x"},
        }},
    }));
    assert_eq!(mcp.events[0]["name"], "docs:search");
    assert_eq!(mcp.events[0]["input"], json!({"q": "x"}));
    let mcp = result(
        &mut session,
        json!({
            "type": "mcpToolCall", "id": "mcp-1", "status": "failed",
            "error": {"message": "server gone"},
        }),
    );
    assert_eq!(mcp[0]["content"], "server gone");
    assert_eq!(mcp[0]["is_error"], true);

    let search = session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {"type": "webSearch", "id": "ws-1", "query": "rust vte"}},
    }));
    assert_eq!(search.events[0]["name"], "web_search");

    // Reasoning and item types this build does not know produce nothing.
    for item_type in ["reasoning", "somethingNew"] {
        let incoming = session.interpret(&json!({
            "method": "item/started",
            "params": {"item": {"type": item_type, "id": "x"}},
        }));
        assert!(incoming.events.is_empty());
    }
}

#[test]
fn codex_app_server_ends_a_turn_three_ways() {
    let end = |status: Value| {
        let mut session = session(true);
        let incoming = session.interpret(&json!({
            "method": "turn/completed",
            "params": {"threadId": THREAD, "turn": status},
        }));
        assert_eq!(incoming.turn, Some(TurnChange::Ended));
        assert_eq!(session.turn_id(), None);
        incoming.events
    };
    assert_eq!(
        end(json!({"id": TURN, "status": "completed"})),
        vec![json!({"kind": "turn_complete", "subtype": "success", "is_error": false})]
    );
    assert_eq!(
        end(json!({"id": TURN, "status": "interrupted"})),
        vec![json!({"kind": "turn_complete", "subtype": "interrupted", "is_error": false})]
    );
    assert_eq!(
        end(json!({"id": TURN, "status": "failed", "error": {"message": "model overloaded"}})),
        vec![
            json!({"kind": "error", "message": "model overloaded"}),
            json!({"kind": "turn_complete", "subtype": "error_during_execution", "is_error": true}),
        ]
    );

    // An error that Codex will retry is not the end of the turn.
    let mut session = session(true);
    let incoming = session.interpret(&json!({
        "method": "error",
        "params": {"error": {"message": "stream dropped"}, "willRetry": true, "turnId": TURN},
    }));
    assert_eq!(
        incoming.events,
        vec![json!({"kind": "error", "message": "stream dropped", "will_retry": true})]
    );
    assert_eq!(incoming.turn, None);
    assert_eq!(session.turn_id(), Some(TURN));
}

#[test]
fn codex_app_server_turns_a_command_approval_into_a_permission_request() {
    let mut session = session(true);
    // The request id is a JSON number, as Codex sends it.
    let incoming = session.interpret(&json!({
        "id": 0,
        "method": "item/commandExecution/requestApproval",
        "params": {
            "kind": "command", "threadId": THREAD, "turnId": TURN, "itemId": "exec-1",
            "command": "/bin/zsh -lc 'touch a.txt'", "cwd": "/work/repo",
            "reason": "The workspace is read-only.",
        },
    }));
    // Nothing is answered until a person decides.
    assert_eq!(incoming.reply, None);
    assert_eq!(
        incoming.events,
        vec![json!({
            "kind": "permission_request",
            "request_id": "n:0",
            "tool_name": "command_execution",
            "input": {
                "command": "/bin/zsh -lc 'touch a.txt'",
                "cwd": "/work/repo",
                "reason": "The workspace is read-only.",
            },
        })]
    );
    // The reply carries the id back as the number it was.
    assert_eq!(
        approval_reply("n:0", false),
        Some(json!({"id": 0, "result": {"decision": "decline"}}))
    );
    assert_eq!(
        approval_reply("n:0", true),
        Some(json!({"id": 0, "result": {"decision": "accept"}}))
    );
}

#[test]
fn codex_app_server_shows_the_file_change_being_approved() {
    let mut session = session(true);
    let changes = json!([{"path": "/work/repo/a.rs", "kind": {"type": "update"}, "diff": "@@"}]);
    session.interpret(&json!({
        "method": "item/started",
        "params": {"item": {"type": "fileChange", "id": "fc-1", "changes": changes, "status": "inProgress"}},
    }));
    let incoming = session.interpret(&json!({
        "id": "req-7",
        "method": "item/fileChange/requestApproval",
        "params": {"threadId": THREAD, "turnId": TURN, "itemId": "fc-1", "reason": "outside the workspace"},
    }));
    assert_eq!(
        incoming.events,
        vec![json!({
            "kind": "permission_request",
            "request_id": "s:req-7",
            "tool_name": "file_change",
            "input": {"changes": changes, "grant_root": null, "reason": "outside the workspace"},
        })]
    );
    // A string id goes back as a string.
    assert_eq!(
        approval_reply("s:req-7", true),
        Some(json!({"id": "req-7", "result": {"decision": "accept"}}))
    );
    // An approval for an item never announced still asks, with no changes.
    let incoming = session.interpret(&json!({
        "id": 3,
        "method": "item/fileChange/requestApproval",
        "params": {"itemId": "unknown"},
    }));
    assert_eq!(incoming.events[0]["input"]["changes"], json!([]));
}

#[test]
fn codex_app_server_request_keys_round_trip_and_refuse_the_rest() {
    assert_eq!(request_key(&json!(0)).as_deref(), Some("n:0"));
    assert_eq!(request_key(&json!(41)).as_deref(), Some("n:41"));
    assert_eq!(request_key(&json!("abc")).as_deref(), Some("s:abc"));
    // Not ids Sgian will hold or echo.
    for bad in [
        json!(1.5),
        json!(null),
        json!({"a": 1}),
        json!("bad id\n"),
        json!(""),
    ] {
        assert_eq!(request_key(&bad), None);
    }
    for bad in ["", "0", "n:", "n:x", "x:1", "s:", "s:bad id"] {
        assert_eq!(approval_reply(bad, true), None, "{bad:?}");
    }

    // An approval whose id cannot be keyed is declined at once.
    let mut session = session(true);
    let incoming = session.interpret(&json!({
        "id": 1.5,
        "method": "item/commandExecution/requestApproval",
        "params": {"command": "x"},
    }));
    assert_eq!(
        incoming.reply,
        Some(json!({"id": 1.5, "result": {"decision": "decline"}}))
    );
    assert!(incoming.events.is_empty());
}

#[test]
fn codex_app_server_answers_every_other_request_at_once() {
    let mut session = session(true);
    let mut reply = |method: &str| {
        let incoming = session.interpret(&json!({"id": 5, "method": method, "params": {}}));
        (incoming.reply.expect("an answer"), incoming.events)
    };
    let (answer, events) = reply("item/permissions/requestApproval");
    assert_eq!(
        answer,
        json!({"id": 5, "result": {"permissions": {}, "scope": "turn"}})
    );
    assert_eq!(events[0]["kind"], "error");

    let (answer, events) = reply("item/tool/requestUserInput");
    assert_eq!(answer, json!({"id": 5, "result": {"answers": {}}}));
    assert_eq!(events[0]["kind"], "error");

    let (answer, _) = reply("mcpServer/elicitation/request");
    assert_eq!(answer, json!({"id": 5, "result": {"action": "decline"}}));

    for older in ["applyPatchApproval", "execCommandApproval"] {
        let (answer, _) = reply(older);
        assert_eq!(answer, json!({"id": 5, "result": {"decision": "denied"}}));
    }
    // Tokens are never handled, and a request this build has never heard of
    // still gets an answer.
    for method in [
        "account/chatgptAuthTokens/refresh",
        "attestation/generate",
        "some/new/request",
    ] {
        let (answer, events) = reply(method);
        assert_eq!(answer["id"], 5);
        assert_eq!(answer["error"]["code"], -32601);
        assert!(events.is_empty());
    }
}

#[test]
fn codex_app_server_reads_usage_and_leaves_the_balance() {
    let mut session = session(true);
    let incoming = session.interpret(&json!({
        "method": "thread/tokenUsage/updated",
        "params": {"threadId": THREAD, "turnId": TURN, "tokenUsage": {
            "total": {"totalTokens": 52000, "inputTokens": 51000},
            "last": {"totalTokens": 18000, "inputTokens": 17900, "outputTokens": 100},
            "modelContextWindow": 258400,
        }},
    }));
    assert_eq!(
        incoming.usage,
        vec![Usage::Context {
            used: 17900,
            window: Some(258400)
        }]
    );
    assert!(incoming.events.is_empty());

    let incoming = session.interpret(&json!({
        "method": "account/rateLimits/updated",
        "params": {"rateLimits": {
            "limitId": "codex",
            "primary": {"usedPercent": 24, "windowDurationMins": 10080, "resetsAt": 1798844052},
            "credits": {"hasCredits": true, "balance": "123.45"},
            "planType": "pro",
        }},
    }));
    assert_eq!(
        incoming.usage,
        vec![Usage::RateLimit {
            used_percent: 24,
            window_minutes: Some(10080),
            resets_at: Some(1798844052),
            secondary: false,
        }]
    );
    // Both windows are read, in order.
    let incoming = session.interpret(&json!({
        "method": "account/rateLimits/updated",
        "params": {"rateLimits": {
            "primary": {"usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1798800000},
            "secondary": {"usedPercent": 40, "windowDurationMins": 10080},
        }},
    }));
    assert_eq!(
        incoming.usage,
        vec![
            Usage::RateLimit {
                used_percent: 12,
                window_minutes: Some(300),
                resets_at: Some(1798800000),
                secondary: false,
            },
            Usage::RateLimit {
                used_percent: 40,
                window_minutes: Some(10080),
                resets_at: None,
                secondary: true,
            },
        ]
    );
    // Another quota's numbers are not the account's Codex quota.
    let incoming = session.interpret(&json!({
        "method": "account/rateLimits/updated",
        "params": {"rateLimits": {
            "limitId": "some-other-model",
            "primary": {"usedPercent": 99, "windowDurationMins": 300},
        }},
    }));
    assert!(incoming.usage.is_empty());
    // Out-of-range values are clamped; a missing window is no usage at all.
    let incoming = session.interpret(&json!({
        "method": "account/rateLimits/updated",
        "params": {"rateLimits": {"primary": {"usedPercent": 250.7}}},
    }));
    assert_eq!(
        incoming.usage,
        vec![Usage::RateLimit {
            used_percent: 100,
            window_minutes: None,
            resets_at: None,
            secondary: false,
        }]
    );
    let incoming = session.interpret(&json!({
        "method": "account/rateLimits/updated",
        "params": {"rateLimits": {"credits": {"balance": "1"}}},
    }));
    assert!(incoming.usage.is_empty());
}

#[test]
fn codex_app_server_ignores_what_a_pane_does_not_show() {
    let mut session = session(true);
    for method in [
        "mcpServer/startupStatus/updated",
        "skills/changed",
        "hook/started",
        "hook/completed",
        "account/updated",
        "remoteControl/status/changed",
        "thread/status/changed",
        "serverRequest/resolved",
        "item/reasoning/summaryTextDelta",
        "a/notification/from/the/future",
    ] {
        let incoming =
            session.interpret(&json!({"method": method, "params": {"threadId": THREAD}}));
        assert_eq!(incoming, Incoming::default(), "{method}");
    }
    // Responses to ids that are not Sgian's, and shapeless lines.
    for raw in [
        json!({"id": 99, "result": {}}),
        json!({"id": "other", "result": {}}),
        json!({}),
        json!([1, 2]),
    ] {
        assert_eq!(session.interpret(&raw), Incoming::default());
    }
    assert_eq!(session.turn_id(), Some(TURN));
}
