use crate::acp::{
    antigravity_spawn_args, mode_id, ContextUsage, Incoming, RequestKind, Response, Session,
    SessionOptions,
};
use serde_json::{json, Value};
use std::path::Path;

// ----- Agent Client Protocol -----
//
// Message shapes follow Antigravity (`agy acp`) 1.6.4: a live handshake, a
// turn, a denied approval, a cancel and a resume. The ids, paths and model
// names here are made up.

const SID: &str = "0a1b2c3d-0000-4000-8000-000000000001";
const OLD_SID: &str = "0a1b2c3d-0000-4000-8000-000000000002";

fn options<'a>(
    mode: &'a str,
    model: Option<&'a str>,
    resume: Option<&'a str>,
) -> SessionOptions<'a> {
    SessionOptions {
        cwd: Path::new("/work/repo"),
        model,
        permission_mode: mode,
        resume_session_id: resume,
    }
}

fn initialize_result(capabilities: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": "sgian-init",
        "result": {
            "protocolVersion": 1,
            "agentCapabilities": capabilities,
            "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.4"},
            "authMethods": [{"id": "oauth-personal", "name": "Continue with Google"}],
        },
    })
}

fn full_capabilities() -> Value {
    json!({
        "loadSession": true,
        "promptCapabilities": {"image": true},
        "sessionCapabilities": {"resume": {}, "load": {}},
    })
}

fn session_result(session_id: Option<&str>) -> Value {
    let mut result = json!({
        "models": {
            "availableModels": [
                {"modelId": "model-high", "name": "Model (High)"},
                {"modelId": "model-low", "name": "Model (Low)"},
            ],
            "currentModelId": "model-high",
        },
        "modes": {
            "currentModeId": "default",
            "availableModes": [
                {"id": "default", "name": "Default"},
                {"id": "accept-edits", "name": "Accept edits"},
                {"id": "auto", "name": "Auto"},
                {"id": "plan", "name": "Plan"},
            ],
        },
    });
    if let Some(session_id) = session_id {
        result["sessionId"] = json!(session_id);
    }
    json!({"jsonrpc": "2.0", "id": "sgian-session", "result": result})
}

/// A session that has finished its handshake in the default mode.
fn open_session() -> Session {
    let mut session = Session::new(options("default", None, None));
    session.interpret(&initialize_result(full_capabilities()));
    session.interpret(&session_result(Some(SID)));
    session
}

fn update(body: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": SID, "update": body},
    })
}

fn chunk(text: &str, message_id: Option<&str>) -> Value {
    let mut body = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text},
    });
    if let Some(message_id) = message_id {
        body["messageId"] = json!(message_id);
    }
    update(body)
}

fn tool_call(status: &str) -> Value {
    update(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_1",
        "status": status,
        "kind": "edit",
        "title": "File hello.txt",
        "locations": [{"path": "/work/repo/hello.txt"}],
        "rawInput": {"Path": "/work/repo/hello.txt", "Content": "hi"},
    }))
}

fn permission_request(id: Value, options: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/request_permission",
        "params": {
            "sessionId": SID,
            "toolCall": {
                "toolCallId": "call_1",
                "status": "pending",
                "kind": "edit",
                "title": "File hello.txt",
                "locations": [{"path": "/work/repo/hello.txt"}],
                "rawInput": {"Path": "/work/repo/hello.txt", "Content": "hi"},
                "content": [{"type": "diff", "path": "/work/repo/hello.txt", "newText": "hi"}],
            },
            "options": options,
        },
    })
}

fn both_options() -> Value {
    json!([
        {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
        {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
    ])
}

fn kinds(incoming: &Incoming) -> Vec<&str> {
    incoming
        .events
        .iter()
        .map(|event| event["kind"].as_str().unwrap_or(""))
        .collect()
}

fn ok(kind: RequestKind) -> Option<Response> {
    Some(Response { kind, error: None })
}

#[test]
fn acp_antigravity_always_disables_telemetry_and_skips_permissions_only_when_chosen() {
    assert_eq!(
        antigravity_spawn_args("default"),
        vec!["acp".to_string(), "--disable-telemetry".to_string()]
    );
    for mode in ["manual", "plan", "acceptEdits", "auto", ""] {
        assert!(
            !antigravity_spawn_args(mode).contains(&"--dangerously-skip-permissions".to_string()),
            "{mode} must not skip permissions"
        );
    }
    for mode in ["dontAsk", "bypassPermissions", "bypass", "yolo"] {
        assert_eq!(
            antigravity_spawn_args(mode),
            vec![
                "acp".to_string(),
                "--disable-telemetry".to_string(),
                "--dangerously-skip-permissions".to_string()
            ]
        );
    }
}

#[test]
fn acp_pane_modes_map_to_session_modes() {
    assert_eq!(mode_id("default"), None);
    assert_eq!(mode_id("manual"), None);
    assert_eq!(mode_id("plan"), Some("plan"));
    assert_eq!(mode_id("acceptEdits"), Some("accept-edits"));
    assert_eq!(mode_id("auto"), Some("auto"));
    // A pane that skips permissions does so with a flag, not a mode.
    assert_eq!(mode_id("bypassPermissions"), None);
}

#[test]
fn acp_initialize_offers_no_file_or_terminal_methods() {
    let session = Session::new(options("default", None, None));
    let line: Value = serde_json::from_str(&session.initialize_line("9.9.9")).unwrap();
    assert_eq!(line["method"], "initialize");
    assert_eq!(line["params"]["protocolVersion"], 1);
    assert_eq!(
        line["params"]["clientCapabilities"],
        json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false})
    );
    assert_eq!(
        line["params"]["clientInfo"],
        json!({"name": "sgian", "title": "Sgian", "version": "9.9.9"})
    );
}

#[test]
fn acp_handshake_opens_a_new_session() {
    let mut session = Session::new(options("default", None, None));
    let incoming = session.interpret(&initialize_result(full_capabilities()));
    assert_eq!(incoming.response, ok(RequestKind::Initialize));
    assert_eq!(
        incoming.agent.as_deref(),
        Some("Antigravity ACP Server 1.6.4")
    );
    assert_eq!(incoming.replies.len(), 1);
    assert_eq!(incoming.replies[0]["method"], "session/new");
    assert_eq!(
        incoming.replies[0]["params"],
        json!({"cwd": "/work/repo", "mcpServers": []})
    );
    assert_eq!(session.session_id(), None);

    let incoming = session.interpret(&session_result(Some(SID)));
    assert_eq!(incoming.response, ok(RequestKind::Session));
    assert_eq!(
        incoming.events,
        vec![json!({"kind": "session", "session_id": SID, "model": "model-high"})]
    );
    assert!(incoming.replies.is_empty(), "the default mode sets nothing");
    assert_eq!(session.session_id(), Some(SID));
}

#[test]
fn acp_initialize_is_judged_by_shape() {
    let mut session = Session::new(options("default", None, None));
    // A different version number with the same shape is accepted.
    let mut result = initialize_result(full_capabilities());
    result["result"]["protocolVersion"] = json!(2);
    assert_eq!(
        session.interpret(&result).response,
        ok(RequestKind::Initialize)
    );

    let mut session = Session::new(options("default", None, None));
    let incoming = session.interpret(&json!({"id": "sgian-init", "result": {"hello": true}}));
    assert!(incoming.replies.is_empty());
    assert!(incoming.response.unwrap().error.is_some());

    let mut session = Session::new(options("default", None, None));
    let incoming = session
        .interpret(&json!({"id": "sgian-init", "error": {"code": -32600, "message": "no thanks"}}));
    assert_eq!(
        incoming.response,
        Some(Response {
            kind: RequestKind::Initialize,
            error: Some("no thanks".to_string())
        })
    );
}

#[test]
fn acp_session_sets_the_mode_and_model_the_pane_asked_for() {
    let mut session = Session::new(options("plan", Some("model-low"), None));
    session.interpret(&initialize_result(full_capabilities()));
    let incoming = session.interpret(&session_result(Some(SID)));
    assert_eq!(
        incoming.events,
        vec![json!({"kind": "session", "session_id": SID, "model": "model-low"})]
    );
    assert_eq!(incoming.replies.len(), 2);
    assert_eq!(incoming.replies[0]["method"], "session/set_mode");
    assert_eq!(
        incoming.replies[0]["params"],
        json!({"sessionId": SID, "modeId": "plan"})
    );
    assert_eq!(incoming.replies[1]["method"], "session/set_model");
    assert_eq!(
        incoming.replies[1]["params"],
        json!({"sessionId": SID, "modelId": "model-low"})
    );
    // Their answers end nothing and say nothing unless refused.
    assert_eq!(
        session.interpret(&json!({"id": "sgian-mode", "result": {}})),
        Incoming::default()
    );
    let refused =
        session.interpret(&json!({"id": "sgian-model", "error": {"message": "not today"}}));
    assert_eq!(kinds(&refused), vec!["error"]);
}

#[test]
fn acp_session_says_so_when_the_agent_lacks_the_mode_or_model() {
    let mut session = Session::new(options("auto", Some("model-unknown"), None));
    session.interpret(&initialize_result(full_capabilities()));
    let mut result = session_result(Some(SID));
    result["result"]["modes"]["availableModes"] = json!([{"id": "default"}]);
    let incoming = session.interpret(&result);
    assert!(incoming.replies.is_empty());
    assert_eq!(kinds(&incoming), vec!["session", "error", "error"]);
    assert_eq!(incoming.events[0]["model"], "model-high");
}

#[test]
fn acp_resumes_without_replay_when_the_agent_can() {
    let mut session = Session::new(options("default", None, Some(OLD_SID)));
    let incoming = session.interpret(&initialize_result(full_capabilities()));
    assert_eq!(incoming.replies[0]["method"], "session/resume");
    assert_eq!(incoming.replies[0]["params"]["sessionId"], OLD_SID);
    // The answer may leave the id out.
    let incoming = session.interpret(&session_result(None));
    assert_eq!(incoming.response, ok(RequestKind::Session));
    assert_eq!(session.session_id(), Some(OLD_SID));
}

#[test]
fn acp_loads_and_drops_the_replay_when_the_agent_cannot_resume() {
    let mut session = Session::new(options("default", None, Some(OLD_SID)));
    let incoming = session.interpret(&initialize_result(json!({"loadSession": true})));
    assert_eq!(incoming.replies[0]["method"], "session/load");
    for body in [
        json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "old"}}),
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "old"}}),
    ] {
        let replay = json!({
            "method": "session/update",
            "params": {"sessionId": OLD_SID, "update": body},
        });
        assert_eq!(session.interpret(&replay), Incoming::default());
    }
    let incoming = session.interpret(&session_result(Some(OLD_SID)));
    assert_eq!(kinds(&incoming), vec!["session"]);
    assert_eq!(session.session_id(), Some(OLD_SID));
}

#[test]
fn acp_starts_a_new_session_when_the_agent_cannot_resume_at_all() {
    let mut session = Session::new(options("default", None, Some(OLD_SID)));
    let incoming = session.interpret(&initialize_result(json!({})));
    assert_eq!(incoming.replies[0]["method"], "session/new");
    assert!(incoming.replies[0]["params"].get("sessionId").is_none());
    assert_eq!(kinds(&incoming), vec!["error"]);
}

#[test]
fn acp_unknown_saved_session_falls_back_to_a_new_one_on_the_same_connection() {
    let mut session = Session::new(options("default", None, Some(OLD_SID)));
    session.interpret(&initialize_result(full_capabilities()));
    let incoming = session.interpret(&json!({
        "id": "sgian-session",
        "error": {"code": -32002, "message": format!("Session not found: {OLD_SID}")},
    }));
    assert_eq!(incoming.response, None, "not a failed handshake");
    assert_eq!(kinds(&incoming), vec!["error"]);
    assert_eq!(incoming.replies[0]["method"], "session/new");

    let incoming = session.interpret(&session_result(Some(SID)));
    assert_eq!(incoming.response, ok(RequestKind::Session));
    assert_eq!(session.session_id(), Some(SID));

    // A refused `session/new` is a failed handshake.
    let mut session = Session::new(options("default", None, None));
    session.interpret(&initialize_result(full_capabilities()));
    let incoming = session.interpret(
        &json!({"id": "sgian-session", "error": {"code": -32000, "message": "sign in first"}}),
    );
    assert_eq!(
        incoming.response,
        Some(Response {
            kind: RequestKind::Session,
            error: Some("sign in first".to_string())
        })
    );
    assert!(incoming.replies.is_empty());
}

#[test]
fn acp_unsafe_ids_are_not_stored() {
    let mut session = Session::new(options("default", None, Some("bad id; rm -rf")));
    let incoming = session.interpret(&initialize_result(full_capabilities()));
    assert_eq!(incoming.replies[0]["method"], "session/new");
    let incoming = session.interpret(&session_result(Some("bad id\n")));
    assert!(incoming.response.unwrap().error.is_some());
    assert_eq!(session.session_id(), None);
}

#[test]
fn acp_prompt_needs_a_session_and_no_running_turn() {
    let mut session = Session::new(options("default", None, None));
    assert_eq!(session.prompt(1, "hello"), None);

    let mut session = open_session();
    let line = session.prompt(7, "hello").unwrap();
    assert_eq!(line["id"], "sgian-prompt-7");
    assert_eq!(line["method"], "session/prompt");
    assert_eq!(
        line["params"],
        json!({"sessionId": SID, "prompt": [{"type": "text", "text": "hello"}]})
    );
    assert!(session.turn_running());
    assert_eq!(session.prompt(8, "again"), None, "ACP cannot steer");
}

#[test]
fn acp_a_prompt_that_was_never_written_is_not_running() {
    let mut session = open_session();
    session.prompt(7, "hello").unwrap();
    // Another prompt's seq changes nothing.
    session.prompt_not_sent(6);
    assert!(session.turn_running());
    session.prompt_not_sent(7);
    assert!(!session.turn_running());
    assert!(session.cancel().is_empty());
    assert!(session.prompt(8, "again").is_some());
}

#[test]
fn acp_a_text_turn_becomes_one_message() {
    let mut session = open_session();
    session.prompt(1, "say hello").unwrap();
    let first = session.interpret(&chunk("hello ", Some("step-1")));
    assert_eq!(kinds(&first), vec!["message_start", "text_delta"]);
    let second = session.interpret(&chunk("there", Some("step-1")));
    assert_eq!(
        second.events,
        vec![json!({"kind": "text_delta", "text": "there"})]
    );

    let end = session.interpret(&json!({
        "id": "sgian-prompt-1",
        "result": {"stopReason": "end_turn", "usage": {"totalTokens": 12}},
    }));
    assert_eq!(kinds(&end), vec!["message_complete", "turn_complete"]);
    assert_eq!(end.events[1]["subtype"], "success");
    assert!(end.turn_ended);
    assert_eq!(end.request_seq, Some(1));
    assert_eq!(end.response, ok(RequestKind::Prompt));
    assert!(!session.turn_running());
    assert!(session.prompt(2, "next").is_some());
}

#[test]
fn acp_a_new_message_id_closes_the_message_before_it() {
    let mut session = open_session();
    session.prompt(1, "go").unwrap();
    session.interpret(&chunk("one", Some("step-1")));
    let next = session.interpret(&chunk("two", Some("step-2")));
    assert_eq!(
        kinds(&next),
        vec!["message_complete", "message_start", "text_delta"]
    );
    // A chunk with no id belongs to the open message.
    let more = session.interpret(&chunk("three", None));
    assert_eq!(kinds(&more), vec!["text_delta"]);
}

#[test]
fn acp_only_text_content_is_shown() {
    let mut session = open_session();
    session.prompt(1, "go").unwrap();
    let image = update(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "image", "data": "AAAA", "mimeType": "image/png"},
    }));
    assert_eq!(session.interpret(&image), Incoming::default());
}

#[test]
fn acp_updates_sgian_does_not_use_are_dropped() {
    let mut session = open_session();
    for body in [
        json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "x"}}),
        json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "x"}}),
        json!({"sessionUpdate": "plan", "entries": []}),
        json!({"sessionUpdate": "session_info_update", "title": "A title"}),
        json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
        json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}),
        json!({"sessionUpdate": "config_option_update", "configOptions": []}),
        json!({"sessionUpdate": "something_new"}),
    ] {
        assert_eq!(session.interpret(&update(body)), Incoming::default());
    }
    // So is an update for some other session, and any other notification.
    let other = json!({
        "method": "session/update",
        "params": {"sessionId": OLD_SID, "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "not ours"},
        }},
    });
    assert_eq!(session.interpret(&other), Incoming::default());
    assert_eq!(
        session.interpret(&json!({"method": "some/notification", "params": {}})),
        Incoming::default()
    );
}

#[test]
fn acp_a_tool_call_becomes_a_use_and_a_result() {
    let mut session = open_session();
    session.prompt(1, "write it").unwrap();
    session.interpret(&chunk("On it.", Some("step-1")));
    let started = session.interpret(&tool_call("in_progress"));
    assert_eq!(kinds(&started), vec!["message_complete", "tool_use"]);
    assert_eq!(
        started.events[1],
        json!({
            "kind": "tool_use",
            "id": "call_1",
            "name": "edit",
            "input": {
                "title": "File hello.txt",
                "locations": [{"path": "/work/repo/hello.txt"}],
                "raw_input": {"Path": "/work/repo/hello.txt", "Content": "hi"},
            },
        })
    );
    // The agent repeats the call while it waits and runs.
    assert_eq!(
        session.interpret(&tool_call("pending")),
        Incoming::default()
    );
    let waiting = update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "pending",
    }));
    assert_eq!(session.interpret(&waiting), Incoming::default());

    let done = update(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_1",
        "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "written"}}],
    }));
    let done = session.interpret(&done);
    assert_eq!(kinds(&done), vec!["tool_result"]);
    assert_eq!(done.events[0]["tool_use_id"], "call_1");
    assert_eq!(done.events[0]["is_error"], false);
    // A second result for the same call is not repeated.
    let again = update(json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "call_1", "status": "completed",
    }));
    assert_eq!(session.interpret(&again), Incoming::default());
}

#[test]
fn acp_a_failed_tool_call_is_an_error_result() {
    let mut session = open_session();
    session.prompt(1, "write it").unwrap();
    session.interpret(&tool_call("in_progress"));
    let failed = update(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_1",
        "status": "failed",
        "rawOutput": "user denied permission for write_file",
    }));
    let failed = session.interpret(&failed);
    assert_eq!(
        failed.events,
        vec![json!({
            "kind": "tool_result",
            "tool_use_id": "call_1",
            "content": "user denied permission for write_file",
            "is_error": true,
        })]
    );
    // A call that arrives already finished gets both events at once.
    let mut finished = tool_call("completed");
    finished["params"]["update"]["toolCallId"] = json!("call_2");
    assert_eq!(
        kinds(&session.interpret(&finished)),
        vec!["tool_use", "tool_result"]
    );
}

#[test]
fn acp_usage_updates_are_the_context_reading() {
    let mut session = open_session();
    let incoming = session.interpret(&update(json!({
        "sessionUpdate": "usage_update",
        "used": 14838,
        "size": 1048576,
        "_meta": {"antigravity": {"turnUsage": {"totalTokens": 14838}}},
    })));
    assert_eq!(
        incoming.usage,
        Some(ContextUsage {
            used: 14838,
            window: Some(1048576)
        })
    );
    assert!(incoming.events.is_empty());
    let no_size = session.interpret(&update(json!({"sessionUpdate": "usage_update", "used": 5})));
    assert_eq!(
        no_size.usage,
        Some(ContextUsage {
            used: 5,
            window: None
        })
    );
}

#[test]
fn acp_an_approval_is_asked_and_answered_for_one_action() {
    let mut session = open_session();
    session.prompt(1, "write it").unwrap();
    // Antigravity sends string ids; the reply must send the same value back.
    let asked = session.interpret(&permission_request(json!("1"), both_options()));
    assert!(
        asked.replies.is_empty(),
        "the person answers, not the module"
    );
    assert_eq!(
        asked.events,
        vec![json!({
            "kind": "permission_request",
            "request_id": "s:1",
            "tool_name": "edit",
            "input": {
                "title": "File hello.txt",
                "locations": [{"path": "/work/repo/hello.txt"}],
                "raw_input": {"Path": "/work/repo/hello.txt", "Content": "hi"},
                "content": [{"type": "diff", "path": "/work/repo/hello.txt", "newText": "hi"}],
            },
        })]
    );
    assert_eq!(
        session.approval_reply("s:1", false),
        Some(json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": {"outcome": {"outcome": "selected", "optionId": "deny"}},
        }))
    );
    assert_eq!(session.approval_reply("s:1", false), None, "answered once");

    session.interpret(&permission_request(json!(2), both_options()));
    assert_eq!(
        session.approval_reply("n:2", true),
        Some(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "result": {"outcome": {"outcome": "selected", "optionId": "allow"}},
        }))
    );
    assert_eq!(session.approval_reply("n:99", true), None);
}

#[test]
fn acp_an_approval_with_no_one_action_allow_is_denied_unasked() {
    let mut session = open_session();
    session.prompt(1, "write it").unwrap();
    let always_only = json!([
        {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
        {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
    ]);
    let asked = session.interpret(&permission_request(json!("1"), always_only));
    assert_eq!(kinds(&asked), vec!["error"]);
    assert_eq!(
        asked.replies,
        vec![json!({
            "jsonrpc": "2.0",
            "id": "1",
            "result": {"outcome": {"outcome": "selected", "optionId": "deny"}},
        })]
    );
    assert_eq!(session.approval_reply("s:1", true), None);

    // With no way to reject either, a denial is `cancelled`.
    let allow_only = json!([{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]);
    session.interpret(&permission_request(json!("2"), allow_only));
    assert_eq!(
        session.approval_reply("s:2", false),
        Some(json!({
            "jsonrpc": "2.0",
            "id": "2",
            "result": {"outcome": {"outcome": "cancelled"}},
        }))
    );
}

#[test]
fn acp_an_approval_for_another_session_or_with_a_bad_id_is_denied() {
    let mut session = open_session();
    let mut other = permission_request(json!("1"), both_options());
    other["params"]["sessionId"] = json!(OLD_SID);
    let incoming = session.interpret(&other);
    assert!(incoming.events.is_empty());
    assert_eq!(incoming.replies[0]["result"]["outcome"]["optionId"], "deny");

    let incoming = session.interpret(&permission_request(json!({"odd": true}), both_options()));
    assert!(incoming.events.is_empty());
    assert_eq!(incoming.replies[0]["id"], json!({"odd": true}));
    assert_eq!(incoming.replies[0]["result"]["outcome"]["optionId"], "deny");
}

#[test]
fn acp_open_approvals_are_bounded() {
    let mut session = open_session();
    session.prompt(1, "go").unwrap();
    for n in 0..16 {
        let asked = session.interpret(&permission_request(json!(n), both_options()));
        assert_eq!(kinds(&asked), vec!["permission_request"]);
    }
    let over = session.interpret(&permission_request(json!(16), both_options()));
    assert!(over.events.is_empty());
    assert_eq!(over.replies[0]["result"]["outcome"]["optionId"], "deny");
    // The same id asked twice is denied the second time, not replaced.
    let twice = session.interpret(&permission_request(json!(3), both_options()));
    assert!(twice.events.is_empty());
    assert_eq!(twice.replies.len(), 1);
}

#[test]
fn acp_other_requests_from_the_agent_are_refused_with_an_answer() {
    let mut session = open_session();
    for method in ["fs/read_text_file", "terminal/create", "something/new"] {
        let incoming = session.interpret(&json!({"id": 5, "method": method, "params": {}}));
        assert!(incoming.events.is_empty());
        assert_eq!(incoming.replies.len(), 1);
        assert_eq!(incoming.replies[0]["id"], 5);
        assert_eq!(incoming.replies[0]["error"]["code"], -32601);
    }
}

#[test]
fn acp_cancel_answers_open_approvals_then_cancels_the_session() {
    let mut session = open_session();
    assert!(session.cancel().is_empty(), "nothing to cancel");

    session.prompt(1, "write it").unwrap();
    session.interpret(&permission_request(json!("1"), both_options()));
    let lines = session.cancel();
    assert_eq!(
        lines,
        vec![
            json!({
                "jsonrpc": "2.0",
                "id": "1",
                "result": {"outcome": {"outcome": "cancelled"}},
            }),
            json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": {"sessionId": SID},
            }),
        ]
    );
    assert_eq!(
        session.approval_reply("s:1", true),
        None,
        "already answered"
    );
    assert!(
        session.turn_running(),
        "the prompt's response ends the turn"
    );

    let end =
        session.interpret(&json!({"id": "sgian-prompt-1", "result": {"stopReason": "cancelled"}}));
    assert_eq!(
        end.events,
        vec![json!({"kind": "turn_complete", "subtype": "interrupted", "is_error": false})]
    );
    assert!(end.turn_ended);
}

#[test]
fn acp_stop_reasons_that_are_not_an_end_are_failures() {
    for reason in ["max_tokens", "max_turn_requests", "refusal"] {
        let mut session = open_session();
        session.prompt(1, "go").unwrap();
        let end =
            session.interpret(&json!({"id": "sgian-prompt-1", "result": {"stopReason": reason}}));
        assert_eq!(kinds(&end), vec!["error", "turn_complete"], "{reason}");
        assert_eq!(end.events[1]["subtype"], "error_during_execution");
        assert_eq!(end.events[1]["is_error"], true);
        assert!(end.turn_ended);
    }
}

#[test]
fn acp_a_refused_prompt_ends_the_turn_as_a_failure() {
    let mut session = open_session();
    session.prompt(4, "go").unwrap();
    session.interpret(&permission_request(json!("1"), both_options()));
    let end = session.interpret(
        &json!({"id": "sgian-prompt-4", "error": {"code": -32603, "message": "model unavailable"}}),
    );
    assert_eq!(kinds(&end), vec!["error", "turn_complete"]);
    assert_eq!(end.events[0]["message"], "model unavailable");
    assert_eq!(
        end.response,
        Some(Response {
            kind: RequestKind::Prompt,
            error: Some("model unavailable".to_string())
        })
    );
    assert!(end.turn_ended);
    assert_eq!(
        session.approval_reply("s:1", true),
        None,
        "the turn is over"
    );
}

#[test]
fn acp_a_response_to_a_prompt_that_is_not_running_changes_nothing() {
    let mut session = open_session();
    session.prompt(2, "go").unwrap();
    let stale =
        session.interpret(&json!({"id": "sgian-prompt-1", "result": {"stopReason": "end_turn"}}));
    assert!(stale.events.is_empty());
    assert!(!stale.turn_ended);
    assert!(session.turn_running());
    // Nor does a response to an id Sgian never sent.
    assert_eq!(
        session.interpret(&json!({"id": "someone-else", "result": {}})),
        Incoming::default()
    );
    assert_eq!(
        session.interpret(&json!({"id": 3, "result": {}})),
        Incoming::default()
    );
}
