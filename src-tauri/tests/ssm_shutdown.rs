#![cfg(unix)]

use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn real_helper_publishes_a_failed_termination_before_clearing_stop() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let runtime = root.path();
    let aws = runtime.join("fake-aws");
    // Simulate cancellation inside StartSession. The helper must still
    // terminate the returned session without opening a network connection.
    fs::write(
        &aws,
        r#"#!/bin/sh
case "$2" in
    start-session)
        touch tunnel.stop
        echo '{"SessionId":"test-session","StreamUrl":"invalid","TokenValue":"fixture-token"}'
        ;;
    terminate-session)
        echo private-provider-message >&2
        exit 1
        ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&aws, fs::Permissions::from_mode(0o700)).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_sgian"))
        .current_dir(runtime)
        .env("HOME", runtime)
        .env("SGIAN_MACHINES_HOME", runtime)
        .args([
            "--ssm-tunnel",
            "--target",
            "i-fixture",
            "--remote-port",
            "1234",
        ])
        .arg("--runtime-dir")
        .arg(runtime)
        .arg("--local-sock")
        .arg(runtime.join("daemon.sock"))
        .arg("--aws-bin")
        .arg(aws)
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(!runtime.join("tunnel.stop").exists());
    let receipt: Value =
        serde_json::from_slice(&fs::read(runtime.join("tunnel.shutdown.json")).unwrap()).unwrap();
    assert_eq!(
        receipt,
        json!({"termination":"failed", "audit_acknowledged":false})
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("termination failed"));
    for private in [
        "test-session",
        "fixture-token",
        "private-provider-message",
        "i-fixture",
    ] {
        assert!(!stderr.contains(private));
    }
}
