//! Commit, push and pull requests (`ship.rs`): the parsers, then commit and
//! push against a real repository with a local bare remote, then the
//! pull request requests through a daemon with a stand-in `gh`.

use super::*;
use crate::git::{commit_id, Git};
use crate::ship::{self, job_id_from_url, parse_check, push_refusal, repo_from_url, tidy_log};
use crate::worktree;

#[test]
fn remote_urls_name_their_github_repository() {
    for (url, repo) in [
        ("git@github.com:owner/app.git", "github.com/owner/app"),
        ("git@github.com:owner/app", "github.com/owner/app"),
        ("https://github.com/owner/app.git", "github.com/owner/app"),
        ("https://user@github.com/owner/app/", "github.com/owner/app"),
        (
            "ssh://git@github.example.com:22/team/app.git",
            "github.example.com/team/app",
        ),
        ("http://ghe.local/o-1/r_2.x", "ghe.local/o-1/r_2.x"),
    ] {
        assert_eq!(repo_from_url(url).as_deref(), Some(repo), "{url}");
    }
    for url in [
        "/srv/git/app.git",
        "../remote.git",
        "file:///srv/app.git",
        "https://github.com/owner",
        "https://github.com/a/b/c",
        "git@github.com:owner/app name",
        "https://-flag/owner/app",
        "https://example.com:-1/owner/app",
        "https://example..com/owner/app",
        "ssh://git@not a host/owner/app",
        "git@-host:owner/app.git",
        "https://example.com/something@other.host/owner/app",
        "https://example.com/../app",
        "",
    ] {
        assert_eq!(repo_from_url(url), None, "{url}");
    }
}

#[test]
fn expired_git_budget_reaches_staging_and_message_file_lookup() {
    let test = TestRepo::new();
    let git = Git::at(&test.repo).deadline(Some(Instant::now()));
    let expired = crate::git::GIT_TIMED_OUT;
    assert_eq!(
        git.output(["diff", "--cached", "--quiet"]).unwrap_err(),
        expired
    );
    assert_eq!(ship::message_file(&git, "unused").unwrap_err(), expired);
    assert_eq!(git.commit_id("HEAD").unwrap_err(), expired);
}

#[test]
fn temporary_commit_and_pr_files_are_private_and_distinct() {
    let test = TestRepo::new();
    let git = Git::at(&test.repo);
    let first = ship::message_file(&git, "first").unwrap();
    let second = ship::message_file(&git, "second").unwrap();
    assert_ne!(first.path(), second.path());
    let path = first.path().to_owned();
    assert_eq!(fs::read_to_string(&path).unwrap(), "first");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }
    drop(first);
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(second.path()).unwrap(), "second");
}

#[test]
fn checks_are_read_from_runs_and_statuses() {
    assert_eq!(
        job_id_from_url("https://github.com/o/r/actions/runs/123/job/456"),
        Some(456)
    );
    assert_eq!(
        job_id_from_url("https://github.com/o/r/actions/runs/123/jobs/789?pr=4"),
        Some(789)
    );
    assert_eq!(
        job_id_from_url("https://github.com/o/r/actions/runs/123"),
        None
    );
    assert_eq!(job_id_from_url("https://ci.example.com/build/9"), None);

    let failed = parse_check(&json!({
        "__typename": "CheckRun",
        "name": "test",
        "workflowName": "CI",
        "status": "COMPLETED",
        "conclusion": "FAILURE",
        "detailsUrl": "https://github.com/o/r/actions/runs/1/job/2",
    }))
    .unwrap();
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.job_id, Some(2));
    assert_eq!(failed.workflow.as_deref(), Some("CI"));
    let running = parse_check(&json!({
        "__typename": "CheckRun", "name": "lint", "status": "IN_PROGRESS", "conclusion": "",
    }))
    .unwrap();
    assert_eq!(running.state, "pending");
    for (conclusion, state) in [
        ("SUCCESS", "passed"),
        ("TIMED_OUT", "failed"),
        ("CANCELLED", "cancelled"),
        ("SKIPPED", "skipped"),
        ("NEUTRAL", "neutral"),
    ] {
        let check = parse_check(&json!({
            "name": "x", "status": "COMPLETED", "conclusion": conclusion,
        }))
        .unwrap();
        assert_eq!(check.state, state, "{conclusion}");
    }
    let status = parse_check(&json!({
        "__typename": "StatusContext",
        "context": "deploy/preview",
        "state": "ERROR",
        "targetUrl": "https://deploy.example.com/1",
    }))
    .unwrap();
    assert_eq!(
        (status.name.as_str(), status.state.as_str(), status.job_id),
        ("deploy/preview", "failed", None)
    );
    assert!(parse_check(&json!({ "status": "COMPLETED" })).is_none());
}

#[test]
fn failed_logs_are_tidied_to_their_end_without_escapes() {
    let raw = "test\tRun tests\t2026-12-01T10:00:00.1234567Z \u{1b}[31mFAIL\u{1b}[0m src/a.rs\n\
               test\tRun tests\t2026-12-01T10:00:01.0000000Z \u{1b}]8;;https://x\u{7}link\u{1b}]8;;\u{1b}\\ done\u{7}\n\
               test\tPost job\t2026-12-01T10:00:02.0000000Z cleanup\n";
    let (text, truncated) = tidy_log(raw);
    assert!(!truncated);
    assert_eq!(
        text,
        "== Run tests ==\nFAIL src/a.rs\nlink done\n== Post job ==\ncleanup"
    );

    let long: String = (0..500)
        .map(|n| format!("j\tstep\t2026-12-01T10:00:00.0Z line {n}\n"))
        .collect();
    let (text, truncated) = tidy_log(&long);
    assert!(truncated);
    assert_eq!(text.lines().count(), ship::LOG_TAIL_LINES);
    assert!(text.ends_with("line 499"));

    let wide: String = (0..150)
        .map(|n| format!("j\tstep\t{n} {}\n", "x".repeat(300)))
        .collect();
    let (text, truncated) = tidy_log(&wide);
    assert!(truncated);
    assert!(text.len() <= ship::LOG_TAIL_BYTES);
    assert!(text.ends_with(&"x".repeat(300)));
    let (text, truncated) = tidy_log(&format!("{}END", "λ".repeat(ship::LOG_TAIL_BYTES)));
    assert!(truncated);
    assert!(text.len() <= ship::LOG_TAIL_BYTES);
    assert!(text.ends_with("END"));
}

#[test]
fn pushes_are_refused_for_detached_heads_other_names_and_the_default_branch() {
    let h = Some("abc");
    assert!(push_refusal(None, h, Some("origin"), None, None)
        .unwrap()
        .contains("detached"));
    assert!(push_refusal(Some("fix"), None, Some("origin"), None, None)
        .unwrap()
        .contains("no commits"));
    assert!(push_refusal(Some("fix"), h, None, None, None)
        .unwrap()
        .contains("no remote"));
    assert!(
        push_refusal(Some("main"), h, Some("origin"), None, Some("main"))
            .unwrap()
            .contains("default branch")
    );
    assert!(push_refusal(
        Some("fix"),
        h,
        Some("origin"),
        Some("origin/other"),
        Some("main")
    )
    .unwrap()
    .contains("tracks origin/other"));
    assert_eq!(
        push_refusal(Some("fix"), h, Some("origin"), None, Some("main")),
        None
    );
    assert_eq!(
        push_refusal(
            Some("fix"),
            h,
            Some("origin"),
            Some("origin/fix"),
            Some("main")
        ),
        None
    );
}

/// A repository whose `main` is on a local bare `origin`, with a worktree
/// `fix` cut from `origin/main`.
struct Remote {
    test: TestRepo,
    bare: PathBuf,
    worktree: PathBuf,
}

impl Remote {
    fn new() -> Self {
        let test = TestRepo::new();
        let bare = test.worktrees.parent().unwrap().join("origin.git");
        let status = std::process::Command::new("git")
            .args(["init", "--quiet", "--bare", "--initial-branch=main"])
            .arg(&bare)
            .status()
            .unwrap();
        assert!(status.success());
        test.git(&["remote", "add", "origin", &bare.to_string_lossy()]);
        test.git(&["push", "--quiet", "--set-upstream", "origin", "main"]);
        test.git(&["remote", "set-head", "origin", "main"]);
        let created = worktree::create(&test.worktrees, &test.repo, "fix", None, None).unwrap();
        let worktree = PathBuf::from(created.worktree.path);
        Self {
            test,
            bare,
            worktree,
        }
    }

    fn remote_commit(&self, branch: &str) -> Option<String> {
        Git::at(&self.bare)
            .run([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .ok()
    }
}

#[test]
fn a_missing_default_or_upstream_must_be_confirmed() {
    let remote = Remote::new();
    let wt = &remote.worktree;
    let git = Git::at(wt);
    // An added remote may not have a HEAD yet. A first push can still use it.
    git.run(["remote", "set-head", "origin", "--delete"])
        .unwrap();
    let status = ship::status(wt).unwrap();
    assert!(status.default_branch.is_none());
    assert!(status.upstream.is_none());
    assert!(status.push_blocked.is_none());

    // A direct ref exists but has no symbolic target. A quiet exit from
    // symbolic-ref must not be mistaken for absence in this case.
    git.run(["update-ref", "refs/remotes/origin/HEAD", "HEAD"])
        .unwrap();
    assert!(ship::status(wt).unwrap_err().contains("default branch"));
    git.run(["remote", "set-head", "origin", "main"]).unwrap();

    // Missing remote-tracking data must not turn a configured upstream
    // into an implicit request to replace it on the next push.
    git.run(["config", "branch.fix.remote", "origin"]).unwrap();
    git.run(["config", "branch.fix.merge", "refs/heads/missing"])
        .unwrap();
    let err = ship::push(&git, Instant::now() + ship::PUSH_TIMEOUT).unwrap_err();
    assert!(err.contains("upstream"), "{err}");
    assert_eq!(remote.remote_commit("fix"), None);
    assert_eq!(
        git.run(["config", "branch.fix.merge"]).unwrap(),
        "refs/heads/missing"
    );
}

#[cfg(unix)]
#[test]
fn slow_default_branch_and_failed_upstream_lookups_cannot_start_a_push() {
    use std::os::unix::fs::PermissionsExt;
    let remote = Remote::new();
    let bin = tempfile::tempdir().unwrap();
    let script = bin.path().join("git");
    // Only this Git instance sees the wrapper. Every other query goes to
    // the real git against this test's private local repository.
    fs::write(
        &script,
        r#"#!/bin/sh
export PATH="$ORIGINAL_PATH"
case " $* " in
  *" push "*) touch "$MARKERS/push"; exit 100 ;;
  *" $QUERY "*)
    touch "$MARKERS/$MODE"
    if [ "$MODE" = slow ]; then sleep 15; fi
    echo "injected metadata error" >&2
    exit 128 ;;
esac
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let git = Git::at(&remote.test.repo)
        .env("PATH", bin.path())
        .env("ORIGINAL_PATH", path)
        .env("MARKERS", bin.path());
    let slow = git
        .in_dir(&remote.test.repo)
        .env("QUERY", "symbolic-ref --quiet refs/remotes/origin/HEAD")
        .env("MODE", "slow")
        .deadline(Some(Instant::now() + Duration::from_secs(2)));
    let error = ship::push(&slow, Instant::now() + ship::PUSH_TIMEOUT).unwrap_err();
    assert!(bin.path().join("slow").exists(), "{error}");
    assert!(error.contains(crate::git::GIT_TIMED_OUT), "{error}");

    // Give the feature branch a mismatched upstream. If discovery silently
    // forgot it the push would be allowed and set a new upstream.
    let wt = &remote.worktree;
    Git::at(wt)
        .run(["branch", "--set-upstream-to=origin/main", "fix"])
        .unwrap();
    let failed = git
        .in_dir(wt)
        .env("QUERY", "@{upstream}")
        .env("MODE", "failed");
    let error = ship::push(&failed, Instant::now() + ship::PUSH_TIMEOUT).unwrap_err();
    assert!(bin.path().join("failed").exists(), "{error}");
    assert!(error.contains("injected metadata error"), "{error}");
    assert!(!bin.path().join("push").exists());
    assert_eq!(remote.remote_commit("fix"), None);
}

#[test]
fn discovery_and_execution_respect_an_expired_git_budget() {
    use crate::gitdiff::{self, DiffOptions, DiffScope};
    let remote = Remote::new();
    let wt = &remote.worktree;
    let git = Git::at(wt);
    let plan = gitdiff::plan_scope(&git, DiffScope::Branch, None).unwrap();
    let expired = Git::at(wt).deadline(Some(Instant::now()));
    let timeout = crate::git::GIT_TIMED_OUT;
    for scope in [DiffScope::Branch, DiffScope::Uncommitted, DiffScope::Staged] {
        assert_eq!(
            gitdiff::plan_scope(&expired, scope, None).unwrap_err(),
            timeout
        );
    }
    assert!(gitdiff::run(&expired, &plan, &DiffOptions::default())
        .unwrap_err()
        .ends_with(timeout));
    assert!(worktree::list_in(&remote.test.worktrees, &expired)
        .unwrap_err()
        .ends_with(timeout));
    assert!(ship::commit(&expired, "unused", true)
        .unwrap_err()
        .ends_with(timeout));
    assert_eq!(ship::push(&git, Instant::now()).unwrap_err(), timeout);
    assert_eq!(remote.remote_commit("fix"), None);
}

#[test]
fn commit_takes_every_change_or_only_the_staged_ones() {
    let remote = Remote::new();
    let wt = &remote.worktree;
    fs::write(wt.join("README.md"), "changed\n").unwrap();
    fs::write(wt.join("new.txt"), "new\n").unwrap();
    fs::write(wt.join(".env"), "IGNORED=1\n").unwrap();

    let status = ship::status(wt).unwrap();
    assert_eq!(status.branch.as_deref(), Some("fix"));
    assert!(status.dirty);
    assert_eq!(status.remote.as_deref(), Some("origin"));
    assert_eq!(status.upstream, None);
    assert_eq!(status.default_branch.as_deref(), Some("main"));
    assert_eq!(status.pr_base.as_deref(), Some("main"));
    assert!(status.commits.is_empty());
    assert_eq!(status.push_blocked, None);
    // A local path is not a GitHub repository; gh is left to work it out.
    assert_eq!(status.remote_repo, None);

    let error = ship::commit(&Git::at(wt), "  ", true).unwrap_err();
    assert!(error.contains("needs a message"), "{error}");
    let error = ship::commit(&Git::at(wt), "only staged", false).unwrap_err();
    assert!(error.contains("nothing is staged"), "{error}");

    let committed =
        ship::commit(&Git::at(wt), "Change the readme\n\nAnd add a file.", true).unwrap();
    assert_eq!(committed.subject, "Change the readme");
    assert_eq!(committed.files, 2, "ignored .env stays out");
    assert_eq!(committed.branch.as_deref(), Some("fix"));
    assert_eq!(committed.commit, commit_id(wt, "HEAD").unwrap());
    let body = Git::at(wt).run(["log", "-1", "--format=%B"]).unwrap();
    assert_eq!(body.trim_end(), "Change the readme\n\nAnd add a file.");
    assert!(!Git::at(wt)
        .git_dir()
        .unwrap()
        .join("SGIAN_COMMIT_MSG")
        .exists());

    let error = ship::commit(&Git::at(wt), "again", true).unwrap_err();
    assert!(error.contains("nothing to commit"), "{error}");

    fs::write(wt.join("a.txt"), "a\n").unwrap();
    fs::write(wt.join("b.txt"), "b\n").unwrap();
    Git::at(wt).run(["add", "a.txt"]).unwrap();
    let committed = ship::commit(&Git::at(wt), "Only a", false).unwrap();
    assert_eq!(committed.files, 1);
    assert!(Git::at(wt)
        .run(["status", "--porcelain"])
        .unwrap()
        .contains("?? b.txt"));

    let status = ship::status(wt).unwrap();
    let subjects: Vec<&str> = status.commits.iter().map(|c| c.subject.as_str()).collect();
    assert_eq!(subjects, ["Only a", "Change the readme"]);
}

/// Hooks are shell scripts here; Windows runs them through Git's own sh,
/// which this test does not set up.
#[cfg(unix)]
#[test]
fn commit_hooks_run_and_their_refusal_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let remote = Remote::new();
    let hooks = remote.test.repo.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    fs::write(&hook, "#!/bin/sh\necho 'lint failed: tabs' >&2\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(remote.worktree.join("x.txt"), "x\n").unwrap();
    let head = commit_id(&remote.worktree, "HEAD").unwrap();
    let error = ship::commit(&Git::at(&remote.worktree), "Add x", true).unwrap_err();
    assert!(error.contains("lint failed: tabs"), "{error}");
    assert_eq!(commit_id(&remote.worktree, "HEAD").unwrap(), head);
}

#[test]
fn push_sets_the_upstream_once_and_never_forces() {
    let remote = Remote::new();
    let wt = &remote.worktree;
    fs::write(wt.join("x.txt"), "x\n").unwrap();
    let first = ship::commit(&Git::at(wt), "Add x", true).unwrap();

    let pushed = ship::push(&Git::at(wt), Instant::now() + ship::PUSH_TIMEOUT).unwrap();
    assert!(pushed.set_upstream);
    assert_eq!(
        (pushed.branch.as_str(), pushed.remote.as_str()),
        ("fix", "origin")
    );
    assert_eq!(remote.remote_commit("fix"), Some(first.commit.clone()));
    let status = ship::status(wt).unwrap();
    assert_eq!(status.upstream.as_deref(), Some("origin/fix"));
    assert_eq!((status.ahead, status.behind), (Some(0), Some(0)));

    fs::write(wt.join("y.txt"), "y\n").unwrap();
    let second = ship::commit(&Git::at(wt), "Add y", true).unwrap();
    assert_eq!(ship::status(wt).unwrap().ahead, Some(1));
    let pushed = ship::push(&Git::at(wt), Instant::now() + ship::PUSH_TIMEOUT).unwrap();
    assert!(!pushed.set_upstream);
    assert_eq!(remote.remote_commit("fix"), Some(second.commit.clone()));

    // Someone else moves the remote branch: the next push is rejected, and
    // the remote keeps their commit.
    let other = remote.test.worktrees.parent().unwrap().join("other");
    let status = std::process::Command::new("git")
        .args(["clone", "--quiet", "--branch", "fix"])
        .arg(&remote.bare)
        .arg(&other)
        .status()
        .unwrap();
    assert!(status.success());
    for args in [
        vec!["config", "user.name", "Other"],
        vec!["config", "user.email", "other@example.invalid"],
        vec!["commit", "--quiet", "--allow-empty", "-m", "theirs"],
        vec!["push", "--quiet", "origin", "fix"],
    ] {
        Git::at(&other).run(args).unwrap();
    }
    let theirs = remote.remote_commit("fix").unwrap();
    fs::write(wt.join("z.txt"), "z\n").unwrap();
    ship::commit(&Git::at(wt), "Add z", true).unwrap();
    assert!(ship::push(&Git::at(wt), Instant::now() + ship::PUSH_TIMEOUT).is_err());
    assert_eq!(remote.remote_commit("fix"), Some(theirs));
}

#[test]
fn push_refuses_the_default_branch_and_a_detached_head() {
    let remote = Remote::new();
    let main_status = ship::status(&remote.test.repo).unwrap();
    assert_eq!(main_status.branch.as_deref(), Some("main"));
    assert_eq!(main_status.pr_base, None, "main has no base of its own");
    let error = ship::push(
        &Git::at(&remote.test.repo),
        Instant::now() + ship::PUSH_TIMEOUT,
    )
    .unwrap_err();
    assert!(error.contains("default branch"), "{error}");

    Git::at(&remote.worktree)
        .run(["checkout", "--quiet", "--detach"])
        .unwrap();
    let error = ship::push(
        &Git::at(&remote.worktree),
        Instant::now() + ship::PUSH_TIMEOUT,
    )
    .unwrap_err();
    assert!(error.contains("detached"), "{error}");
    assert_eq!(remote.remote_commit("fix"), None);
}

#[test]
fn ship_requests_have_the_right_scopes_and_client_timeouts() {
    let target = GitTarget::default();
    for read in [
        DaemonRequest::GitBranchStatus {
            target: target.clone(),
        },
        DaemonRequest::PrStatus {
            target: target.clone(),
        },
    ] {
        assert_eq!(request_scope(&read), ClientScope::Read, "{read:?}");
    }
    let commit: DaemonRequest =
        serde_json::from_value(json!({ "command": "git_commit", "message": "m" })).unwrap();
    assert_eq!(
        commit,
        DaemonRequest::GitCommit {
            target: target.clone(),
            message: "m".into(),
            staged_only: false,
        }
    );
    let create: DaemonRequest =
        serde_json::from_value(json!({ "command": "pr_create", "title": "t" })).unwrap();
    assert_eq!(
        create,
        DaemonRequest::PrCreate {
            target: target.clone(),
            title: "t".into(),
            body: String::new(),
            base: None,
            draft: false,
        }
    );
    let push = DaemonRequest::GitPush {
        target: target.clone(),
    };
    let log = DaemonRequest::PrCheckLog { target, job_id: 9 };
    for write in [&commit, &push, &create, &log] {
        assert_eq!(request_scope(write), ClientScope::Write, "{write:?}");
    }
    assert!(client_timeout(&commit) > ship::COMMIT_TIMEOUT);
    assert!(client_timeout(&push) > ship::PUSH_TIMEOUT);
    assert!(client_timeout(&log) > daemon_client::CLIENT_READ_TIMEOUT);
    assert_eq!(
        client_timeout(&DaemonRequest::Ping),
        daemon_client::CLIENT_READ_TIMEOUT
    );
}

#[test]
fn ctl_commit_push_and_pr_parsers() {
    use crate::ctl_git::{parse_ship_args, MessageSource, ShipVerb};
    let parse = |command: &str, values: &[&str]| {
        parse_ship_args(
            command,
            &values.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
        )
    };
    let commit = parse("commit", &["-m", "Fix it", "--staged", "--worktree", "fix"]).unwrap();
    assert_eq!(
        commit.verb,
        ShipVerb::Commit {
            message: MessageSource::Text("Fix it".into()),
            staged_only: true
        }
    );
    assert_eq!(commit.target.worktree.as_deref(), Some("fix"));
    assert_eq!(
        parse("commit", &["--file", "-"]).unwrap().verb,
        ShipVerb::Commit {
            message: MessageSource::File("-".into()),
            staged_only: false
        }
    );
    assert!(parse("commit", &[]).unwrap_err().contains("-m MESSAGE"));
    assert!(parse("commit", &["-m", "a", "-F", "b"]).is_err());
    assert!(parse("commit", &["-m", "a", "extra"]).is_err());
    assert_eq!(parse("push", &[]).unwrap().verb, ShipVerb::Push);
    assert!(parse("push", &["--force"]).is_err());
    assert_eq!(parse("pr", &[]).unwrap().verb, ShipVerb::PrStatus);
    assert_eq!(
        parse("pr", &["--pane", "pane-2"]).unwrap().verb,
        ShipVerb::PrStatus
    );
    assert_eq!(
        parse(
            "pr",
            &[
                "create",
                "--title",
                "T",
                "--body-file",
                "b.md",
                "--base",
                "dev",
                "--draft"
            ]
        )
        .unwrap()
        .verb,
        ShipVerb::PrCreate {
            title: "T".into(),
            body: MessageSource::File("b.md".into()),
            base: Some("dev".into()),
            draft: true,
        }
    );
    assert!(parse("pr", &["create"]).unwrap_err().contains("--title"));
    assert_eq!(
        parse("pr", &["log", "42"]).unwrap().verb,
        ShipVerb::PrLog { job_id: 42 }
    );
    assert!(parse("pr", &["log", "x"]).is_err());
    assert!(parse("pr", &["merge"])
        .unwrap_err()
        .contains("unknown command"));
}

/// Through a daemon, with a stand-in `gh` that records its arguments.
#[cfg(unix)]
#[test]
fn daemon_commits_pushes_and_opens_a_pull_request_through_gh() {
    use std::os::unix::fs::PermissionsExt;
    let remote = Remote::new();
    let bin = remote.test.worktrees.parent().unwrap().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let calls = bin.join("calls.log");
    let gh = bin.join("gh");
    fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{calls}'
case "$1 $2" in
  "pr view")
    if [ -f '{created}' ]; then
      printf '%s' '{{"number":7,"url":"https://github.com/o/r/pull/7","title":"Add x","state":"OPEN","isDraft":true,"baseRefName":"main","headRefName":"fix","statusCheckRollup":[{{"__typename":"CheckRun","name":"test","workflowName":"CI","status":"COMPLETED","conclusion":"FAILURE","detailsUrl":"https://github.com/o/r/actions/runs/1/job/55"}}]}}'
    else
      echo 'no pull requests found for branch "fix"' >&2; exit 1
    fi ;;
  "pr create")
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--body-file" ]; then cp "$2" '{body}'; fi
      shift
    done
    touch '{created}'
    echo 'https://github.com/o/r/pull/7' ;;
  "run view")
    printf 'test\tRun tests\t2026-12-01T10:00:00.0000000Z assertion failed\n' ;;
esac
"#,
            calls = calls.display(),
            created = bin.join("created").display(),
            body = bin.join("body.md").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("SGIAN_GH_BIN", &gh);

    let config = Config {
        worktree_dir: Some(remote.test.worktrees.to_string_lossy().to_string()),
        ..Config::default()
    };
    let daemon = TestDaemon::spawn_with_cwd(config, remote.test.repo.clone());
    let client = daemon.client();
    let target = GitTarget {
        worktree: Some("fix".into()),
        ..GitTarget::default()
    };

    let none: Value = client
        .request(DaemonRequest::PrStatus {
            target: target.clone(),
        })
        .unwrap();
    assert!(none["pull_request"].is_null());
    assert_eq!(none["branch"]["branch"], json!("fix"));

    fs::write(remote.worktree.join("x.txt"), "x\n").unwrap();
    let committed: Value = client
        .request(DaemonRequest::GitCommit {
            target: target.clone(),
            message: "Add x".into(),
            staged_only: false,
        })
        .unwrap();
    assert_eq!(committed["subject"], json!("Add x"));
    let ledger = committed["ledger"].as_str().unwrap().to_string();

    let error = client
        .request::<Value>(DaemonRequest::PrCreate {
            target: target.clone(),
            title: "Add x".into(),
            body: String::new(),
            base: None,
            draft: false,
        })
        .unwrap_err();
    assert!(error.contains("push fix before"), "{error}");

    let pushed: Value = client
        .request(DaemonRequest::GitPush {
            target: target.clone(),
        })
        .unwrap();
    assert_eq!(pushed["set_upstream"], json!(true));

    let created: Value = client
        .request(DaemonRequest::PrCreate {
            target: target.clone(),
            title: "Add x".into(),
            body: "Adds x.\n\n- one".into(),
            base: None,
            draft: true,
        })
        .unwrap();
    assert_eq!(created["url"], json!("https://github.com/o/r/pull/7"));
    assert_eq!(
        fs::read_to_string(bin.join("body.md")).unwrap(),
        "Adds x.\n\n- one"
    );
    let log = fs::read_to_string(&calls).unwrap();
    let create_call = log
        .lines()
        .find(|line| line.starts_with("pr create"))
        .unwrap();
    assert!(
        create_call.starts_with("pr create --head fix --base main --title Add x --body-file "),
        "{create_call}"
    );
    assert!(create_call.ends_with(" --draft"), "{create_call}");
    assert!(
        !log.contains("--repo"),
        "a local remote names no GitHub repository"
    );

    let status: Value = client
        .request(DaemonRequest::PrStatus {
            target: target.clone(),
        })
        .unwrap();
    let pr = &status["pull_request"];
    assert_eq!(pr["number"], json!(7));
    assert_eq!(pr["draft"], json!(true));
    assert_eq!(pr["checks"][0]["state"], json!("failed"));
    assert_eq!(pr["checks"][0]["job_id"], json!(55));

    let failed: Value = client
        .request(DaemonRequest::PrCheckLog {
            target: target.clone(),
            job_id: 55,
        })
        .unwrap();
    assert_eq!(failed["text"], json!("== Run tests ==\nassertion failed"));
    assert!(fs::read_to_string(&calls)
        .unwrap()
        .contains("run view --job 55 --log-failed"));

    let records: Value = client
        .request(DaemonRequest::PaneLedger {
            page: None,
            pane_id: ledger,
            limit: 0,
            verify: false,
        })
        .unwrap();
    let kinds: Vec<&str> = records["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|record| record["type"].as_str())
        .collect();
    for kind in ["git.committed", "git.pushed", "pr.created"] {
        assert!(kinds.contains(&kind), "{kind} in {kinds:?}");
    }
    daemon.shutdown();
}
