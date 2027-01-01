use super::*;
use payload_type::{ENC_CHALLENGE_REQUEST, HANDSHAKE_COMPLETE, HANDSHAKE_REQUEST, OUTPUT};

fn staged(state: &mut SsmStreamState, kind: u32) -> Result<DeliverableFrame, String> {
    let msg = AgentMessage::new(
        MSG_OUTPUT_STREAM_DATA,
        state.expected_incoming_seq(),
        0,
        SsmUuid::new_v4()?,
        1,
        kind,
        b"{}".to_vec(),
    )?;
    state.ingest_inbound(msg, 1)?;
    state
        .next_session_frame()?
        .ok_or_else(|| "not deliverable".to_string())
}

fn deliver(state: &mut SsmStreamState, kind: u32) {
    let frame = staged(state, kind).unwrap();
    state.commit_inbound_delivered(&frame, 2).unwrap();
}

#[test]
fn handshake_is_single_use_even_after_resume_or_implicit_start() {
    for sequence in [
        vec![HANDSHAKE_REQUEST],
        vec![HANDSHAKE_REQUEST, ENC_CHALLENGE_REQUEST],
        vec![HANDSHAKE_REQUEST, HANDSHAKE_COMPLETE],
        vec![
            HANDSHAKE_REQUEST,
            ENC_CHALLENGE_REQUEST,
            HANDSHAKE_COMPLETE,
            OUTPUT,
        ],
        vec![OUTPUT],
    ] {
        for resume in [false, true] {
            let mut state = SsmStreamState::new();
            for &kind in &sequence {
                deliver(&mut state, kind);
            }
            if resume {
                state.prepare_for_resume(3);
            }
            let ready = state.handshake_complete();
            assert!(staged(&mut state, HANDSHAKE_REQUEST)
                .unwrap_err()
                .contains("repeated"));
            assert_eq!(state.expected_incoming_seq(), sequence.len() as i64);
            assert_eq!(ready, state.handshake_complete());
        }
    }
}

#[test]
fn handshake_responder_preserves_an_installed_key_even_if_called_out_of_order() {
    let mut state = SsmStreamState::new();
    let (mut channel, _remote) = mock_channel(vec![]);
    let creds = SsmSessionCredentials {
        session_id: "fixture".into(),
        stream_url: "wss://example.invalid/".into(),
        token_value: String::new(),
    };
    let context = SessionContext {
        creds: &creds,
        aws_bin: "",
        target: "fixture",
    };
    let fixture = [17; 64];
    let mut cipher = Some(SsmKmsCipher::from_client_data_key(&fixture).unwrap());
    let mut frame = staged(&mut state, HANDSHAKE_REQUEST).unwrap();
    frame.payload = br#"{"RequestedClientActions":[]}"#.to_vec();
    let err = respond_to_handshake(&frame, &mut state, &mut cipher, &mut channel, &context, 1)
        .unwrap_err();
    assert!(err.contains("already negotiated"));
    let encrypted = SsmKmsCipher::new_agent_side_for_test(&fixture)
        .unwrap()
        .encrypt(b"fixture")
        .unwrap();
    assert_eq!(cipher.unwrap().decrypt(&encrypted).unwrap(), b"fixture");
    assert_eq!(state.unacked_count(), 0);
}

#[test]
fn retransmitting_the_same_frame_does_not_renegotiate() {
    let mut state = SsmStreamState::new();
    let first = staged(&mut state, HANDSHAKE_REQUEST).unwrap();
    state.commit_inbound_delivered(&first, 2).unwrap();
    let duplicate = AgentMessage::new(
        MSG_OUTPUT_STREAM_DATA,
        0,
        0,
        first.message_id,
        1,
        HANDSHAKE_REQUEST,
        first.payload,
    )
    .unwrap();
    state.ingest_inbound(duplicate, 3).unwrap();
    assert!(state.next_session_frame().unwrap().is_none());
    assert_eq!(state.drain_immediate_acks().len(), 1);
    deliver(&mut state, HANDSHAKE_COMPLETE);
    assert!(state.handshake_complete());
}

#[test]
fn early_error_and_exit_frames_never_open_the_forwarding_gate() {
    let mut state = SsmStreamState::new();
    for kind in [payload_type::STD_ERR, payload_type::EXIT_CODE] {
        deliver(&mut state, kind);
        assert!(!state.handshake_complete());
    }
}

#[test]
fn handshake_control_and_application_data_must_be_in_order() {
    for kind in [ENC_CHALLENGE_REQUEST, HANDSHAKE_COMPLETE] {
        assert!(staged(&mut SsmStreamState::new(), kind).is_err());
        let mut ready = SsmStreamState::new();
        deliver(&mut ready, HANDSHAKE_REQUEST);
        deliver(&mut ready, HANDSHAKE_COMPLETE);
        assert!(staged(&mut ready, kind).is_err());
    }
    let mut negotiating = SsmStreamState::new();
    deliver(&mut negotiating, HANDSHAKE_REQUEST);
    assert!(staged(&mut negotiating, OUTPUT).is_err());
    assert!(!negotiating.handshake_complete());
}

#[test]
fn only_literal_loopback_mocks_can_use_plain_websockets() {
    for host in ["localhost", "sample.invalid", "192.0.2.1", "[2001:db8::1]"] {
        let url = format!("ws://{host}/test?fixture=omitted");
        assert!(channel_url(&url).is_err());
        assert!(!parse_ws_url(&url).err().unwrap().contains("omitted"));
    }
    for host in ["127.0.0.1", "[::1]"] {
        let url = format!("ws://{host}:9000/fixture");
        assert!(
            parse_ws_url(&url).is_err(),
            "the production parser always requires TLS"
        );
        assert!(!channel_url(&url).unwrap().tls);
    }
    for (url, header) in [
        ("wss://[::1]/stream", "[::1]"),
        ("wss://[::1]:8443/stream", "[::1]:8443"),
        ("wss://example.invalid:443/stream", "example.invalid"),
    ] {
        let parsed = channel_url(url).unwrap();
        assert!(parsed.tls);
        assert_eq!(parsed.host_header(), header);
    }
    for url in [
        "wss://[hostname]/",
        "wss://::1/",
        "wss://user@host/",
        "wss://host/url#x",
    ] {
        assert!(channel_url(url).is_err());
    }
}

fn mock_channel(bytes: Vec<u8>) -> (WsStream, TcpStream) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let remote = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (local, _) = listener.accept().unwrap();
    local
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    (
        WsStream {
            io: WsIo::Plain(local),
            read_buf: bytes,
            frag_opcode: None,
            frag_buf: Vec::new(),
        },
        remote,
    )
}

#[test]
fn corrupt_data_never_enters_the_receive_window_or_gets_acknowledged() {
    let mut state = SsmStreamState::new();
    let mut wire = AgentMessage::new(
        MSG_OUTPUT_STREAM_DATA,
        0,
        0,
        SsmUuid::new_v4().unwrap(),
        1,
        OUTPUT,
        vec![1, 2, 3],
    )
    .unwrap()
    .encode()
    .unwrap();
    *wire.last_mut().unwrap() ^= 1;
    assert!(matches!(state.ingest_wire_message(&wire, 1), Err(e) if e.contains("PayloadDigest")));
    assert_eq!(state.expected_incoming_seq(), 0);
    assert!(state.next_session_frame().unwrap().is_none());
    assert!(state.drain_immediate_acks().is_empty());
    assert!(!state.handshake_complete());
}

#[test]
fn closed_channel_propagates_smux_and_keepalive_errors() {
    let (mut channel, _remote) = mock_channel(vec![]);
    channel.io.shutdown();
    let mut state = SsmStreamState::new();
    assert!(enqueue_smux_frame(&mut state, None, &mut channel, &SmuxFrame::syn(3), 1).is_err());
    assert!(channel.send_ping(b"test").is_err());
}

#[test]
fn unfinished_fragments_reject_new_data_but_allow_ping() {
    for opcode in [1, 2, 0x81, 0x82] {
        let (mut channel, _remote) = mock_channel(vec![2, 1, 1, opcode, 1, 2]);
        assert!(channel
            .poll_message()
            .unwrap_err()
            .contains("mid-fragmentation"));
    }
    let (mut channel, _remote) = mock_channel(vec![2, 1, 1, 0x89, 0, 0x80, 1, 2]);
    assert!(matches!(channel.poll_message(), Ok(WsPoll::Binary(bytes)) if bytes == [1, 2]));
}

#[cfg(unix)]
#[test]
fn private_tunnel_requires_the_local_user() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let socket = root.path().join("test.sock");
    let listener = LocalListener::bind_private(&socket).unwrap();
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let _local = std::os::unix::net::UnixStream::connect(socket).unwrap();
    assert!(listener.try_accept().unwrap().is_some());
    assert!(!allow_tunnel_peer(None) || !PEER_UID_SUPPORTED);
    // SAFETY: getuid takes no arguments.
    assert!(!allow_tunnel_peer(Some(
        unsafe { libc::getuid() }.wrapping_add(1)
    )));
}

#[test]
fn session_audit_denials_are_visible_without_daemon_details() {
    let refused = Ok(IpcResponse {
        ok: false,
        result: Value::Null,
        error: Some("private".into()),
    });
    let warning = audit_delivery_warning(&refused).unwrap();
    assert!(warning.contains("write scope"));
    assert!(!warning.contains("private"));
    assert!(!audit_delivery_warning(&Err("private".into()))
        .unwrap()
        .contains("private"));
    assert_eq!(
        audit_delivery_warning(&Ok(IpcResponse {
            ok: true,
            result: Value::Null,
            error: None
        })),
        None
    );
}
