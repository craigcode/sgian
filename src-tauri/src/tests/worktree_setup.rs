//! A repository's setup script for new worktrees (`worktree_setup.rs`):
//! reading and hashing it, approvals, the runner, and the whole flow through
//! a daemon.

use super::*;
use crate::worktree_setup::{self, Approvals, SetupScript};

#[test]
fn a_setup_script_is_read_only_when_it_is_a_small_text_file() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(worktree_setup::read(dir.path()).unwrap(), None);

    let file = dir.path().join(worktree_setup::SETUP_FILE);
    fs::write(&file, "npm ci\n").unwrap();
    let script = worktree_setup::read(dir.path()).unwrap().unwrap();
    assert_eq!(script.content, "npm ci\n");
    assert_eq!(script.hash, crate::git::sha256_hex(b"npm ci\n"));

    fs::write(
        &file,
        vec![b'#'; worktree_setup::SETUP_MAX_BYTES as usize + 1],
    )
    .unwrap();
    assert!(worktree_setup::read(dir.path())
        .unwrap_err()
        .contains("larger than 64 KiB"));

    fs::write(&file, [0xff, 0xfe, b'\n']).unwrap();
    assert!(worktree_setup::read(dir.path())
        .unwrap_err()
        .contains("not UTF-8"));

    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(worktree_setup::read(dir.path())
        .unwrap_err()
        .contains("not a regular file"));

    #[cfg(unix)]
    {
        fs::remove_dir(&file).unwrap();
        let elsewhere = dir.path().join("elsewhere.sh");
        fs::write(&elsewhere, "echo hi\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        assert!(worktree_setup::read(dir.path())
            .unwrap_err()
            .contains("not a regular file"));
    }
}

#[test]
fn approvals_are_kept_per_repository_and_a_damaged_file_grants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut approvals = Approvals::load(dir.path()).unwrap();
    assert!(!approvals.is_approved("git-aaa", "h1"));
    assert!(approvals.approve("git-aaa", "h1"));
    assert!(
        !approvals.approve("git-aaa", "h1"),
        "approving twice adds nothing"
    );
    approvals.save(dir.path()).unwrap();

    let reloaded = Approvals::load(dir.path()).unwrap();
    assert!(reloaded.is_approved("git-aaa", "h1"));
    assert!(
        !reloaded.is_approved("git-bbb", "h1"),
        "another repository asks again"
    );
    assert!(
        !reloaded.is_approved("git-aaa", "h2"),
        "other content asks again"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(Approvals::path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "approvals are private: {mode:o}");
    }

    fs::write(Approvals::path(dir.path()), "{not json").unwrap();
    assert!(Approvals::load(dir.path()).is_err());
}

#[test]
fn concurrent_worktree_approvals_and_staging_use_independent_private_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let script = SetupScript {
        hash: crate::git::sha256_hex(b"local"),
        content: "local".into(),
    };
    let old_temp = Approvals::path(data).with_extension("json.tmp");
    fs::write(&old_temp, "untouched").unwrap();
    let staged = worktree_setup::stage(data, &script).unwrap();
    let old_stage = staged.with_extension("sh.tmp");
    fs::write(&old_stage, "untouched").unwrap();
    let start = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for i in 0..8 {
            let (start, script) = (&start, &script);
            scope.spawn(move || {
                start.wait();
                assert!(Approvals::approve_in(data, "repo", &format!("h{i}")).unwrap());
                worktree_setup::stage(data, script).unwrap();
            });
        }
    });
    let saved = Approvals::load(data).unwrap();
    for i in 0..8 {
        assert!(saved.is_approved("repo", &format!("h{i}")));
    }
    assert!(!Approvals::approve_in(data, "repo", "h0").unwrap());
    assert_eq!(fs::read_to_string(old_temp).unwrap(), "untouched");
    assert_eq!(fs::read_to_string(old_stage).unwrap(), "untouched");
    assert_eq!(fs::read_to_string(&staged).unwrap(), script.content);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [staged, Approvals::path(data)] {
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

/// The runner runs the staged copy, says how it went, then becomes the
/// person's shell; a path is an argument, never part of the program.
#[cfg(unix)]
#[test]
fn the_runner_reports_the_result_and_hands_over_to_the_shell() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data $(touch pwned)");
    fs::create_dir_all(&data).unwrap();
    let run = |content: &str| {
        let script = SetupScript {
            hash: crate::git::sha256_hex(content.as_bytes()),
            content: content.to_string(),
        };
        let staged = worktree_setup::stage(&data, &script).unwrap();
        let args = worktree_setup::runner_args(&staged, "/bin/echo", &["now a shell".to_string()]);
        let output = std::process::Command::new("/bin/sh")
            .args(&args)
            .current_dir(dir.path())
            .env("SGIAN_SETUP_FILE", ".worktreesetup")
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let ok = run("echo installing\n");
    assert!(
        ok.contains("== Running .worktreesetup (approved) =="),
        "{ok}"
    );
    assert!(ok.contains("installing\n"), "{ok}");
    assert!(ok.contains("== Setup finished =="), "{ok}");
    assert!(ok.trim_end().ends_with("now a shell"), "{ok}");

    let failed = run("echo broken; exit 3\n");
    assert!(failed.contains("Setup failed (exit 3)"), "{failed}");
    assert!(
        failed.trim_end().ends_with("now a shell"),
        "the pane stays usable: {failed}"
    );
    assert!(!dir.path().join("pwned").exists());
}

/// End to end: an unapproved script is shown and not run; approving it by
/// hash runs it in a shell pane in the worktree, once; the next worktree
/// runs it straight away; a changed script asks again.
#[cfg(unix)]
#[test]
fn daemon_runs_an_approved_setup_script_in_a_pane_and_asks_again_when_it_changes() {
    let test = TestRepo::new();
    test.write(
        worktree_setup::SETUP_FILE,
        "printf '%s|%s|%s' \"$SGIAN_WORKTREE_NAME\" \"$PWD\" \"$SGIAN_REPO_ROOT\" > setup-ran.txt\n",
    );
    test.git(&["add", "--all"]);
    test.git(&["commit", "--quiet", "-m", "add setup"]);
    // After the runner, a pane's shell just waits.
    let config = Config {
        shell: Some("/bin/sh".to_string()),
        shell_args: Some(vec!["-c".to_string(), "sleep 30".to_string()]),
        worktree_dir: Some(test.worktrees.to_string_lossy().to_string()),
        ..Config::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, test.repo.clone());
    let client = daemon.client();
    let pane_count = || {
        let snapshot: Value = client
            .request(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap");
        snapshot["panes"].as_array().map(Vec::len).unwrap_or(0)
    };
    let before = pane_count();
    let create = |name: &str, skip_setup: bool| -> Value {
        client
            .request(DaemonRequest::WorktreeCreate {
                repo: None,
                name: name.into(),
                branch: None,
                base: None,
                skip_setup,
            })
            .expect("create worktree")
    };

    // Not approved: the script comes back to be read, and nothing runs.
    let first = create("first", false);
    let path = PathBuf::from(first["path"].as_str().unwrap());
    let setup = &first["setup"];
    assert_eq!(setup["approved"], json!(false));
    assert!(setup["content"].as_str().unwrap().contains("setup-ran.txt"));
    let hash = setup["hash"].as_str().unwrap().to_string();
    assert_eq!(pane_count(), before);
    thread::sleep(Duration::from_millis(200));
    assert!(!path.join("setup-ran.txt").exists());

    // Approving other content does nothing.
    let wrong: Result<Value, String> = client.request(DaemonRequest::WorktreeSetup {
        repo: None,
        name: "first".into(),
        approve: Some("0".repeat(64)),
    });
    assert!(wrong.unwrap_err().contains("changed since it was read"));

    // Approving this content runs it in a pane in the worktree.
    let ran: Value = client
        .request(DaemonRequest::WorktreeSetup {
            repo: None,
            name: "first".into(),
            approve: Some(hash.clone()),
        })
        .expect("approve and run");
    assert_eq!(ran["approved"], json!(true));
    let pane_id = ran["pane_id"].as_str().unwrap().to_string();
    assert_eq!(
        wait_for_file(&path.join("setup-ran.txt")),
        format!("first|{}|{}", path.display(), test.repo.display())
    );
    let listed: Value = client
        .request(DaemonRequest::WorktreeList { repo: None })
        .expect("list");
    let entry = listed["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == json!("first"))
        .unwrap();
    assert_eq!(entry["panes"], json!([pane_id]));

    // A restart of that pane is an ordinary shell: the script does not run
    // again.
    fs::remove_file(path.join("setup-ran.txt")).unwrap();
    let _: Value = client
        .request(DaemonRequest::RestartPaneTerminal {
            pane_id: pane_id.clone(),
        })
        .expect("restart");
    thread::sleep(Duration::from_millis(400));
    assert!(!path.join("setup-ran.txt").exists());

    // Approved now: the next worktree runs it straight away, unless asked not to.
    let second = create("second", false);
    assert_eq!(second["setup"]["approved"], json!(true));
    assert!(second["setup"]["pane_id"].is_string());
    let second_path = PathBuf::from(second["path"].as_str().unwrap());
    assert!(wait_for_file(&second_path.join("setup-ran.txt")).starts_with("second|"));
    let skipped = create("third", true);
    assert!(skipped["setup"].is_null());

    // A changed script, on any branch, asks again.
    fs::write(
        second_path.join(worktree_setup::SETUP_FILE),
        "echo changed\n",
    )
    .unwrap();
    let changed: Value = client
        .request(DaemonRequest::WorktreeSetup {
            repo: None,
            name: "second".into(),
            approve: None,
        })
        .expect("setup");
    assert_eq!(changed["approved"], json!(false));
    assert_ne!(changed["hash"], json!(hash));
    let none: Result<Value, String> = client.request(DaemonRequest::WorktreeSetup {
        repo: None,
        name: "missing".into(),
        approve: None,
    });
    assert!(none.is_err());

    // The approval and each run are in the repository's ledger, and the run
    // in its pane's.
    let key = first["ledger"].as_str().unwrap();
    let kinds = |key: &str| -> Vec<String> {
        let ledger: Value = client
            .request(DaemonRequest::PaneLedger {
                page: None,
                pane_id: key.to_string(),
                limit: 0,
                verify: true,
            })
            .expect("ledger");
        ledger["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["type"].as_str().unwrap().to_string())
            .collect()
    };
    let repo_kinds = kinds(key);
    assert_eq!(
        repo_kinds
            .iter()
            .filter(|kind| kind.starts_with("worktree.setup"))
            .collect::<Vec<_>>(),
        [
            "worktree.setup_approved",
            "worktree.setup_started",
            "worktree.setup_started"
        ]
    );
    assert!(kinds(&pane_id).contains(&"worktree.setup_started".to_string()));
}

#[test]
fn ctl_parses_worktree_setup() {
    use crate::ctl_git::{parse_worktree_args, WorktreeCommand};
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse_worktree_args(&args(&["setup", "fix", "--approve", "abc"])).unwrap(),
        WorktreeCommand::Setup {
            name: "fix".into(),
            approve: Some("abc".into()),
            repo: None,
        }
    );
    assert_eq!(
        parse_worktree_args(&args(&["create", "fix", "--no-setup"])).unwrap(),
        WorktreeCommand::Create {
            name: "fix".into(),
            branch: None,
            base: None,
            repo: None,
            skip_setup: true,
        }
    );
    assert!(parse_worktree_args(&args(&["setup"])).is_err());
    assert!(parse_worktree_args(&args(&["create", "fix", "--approve", "x"])).is_err());
    assert!(parse_worktree_args(&args(&["list", "--no-setup"])).is_err());
}
