//! Worktrees, diffs and checkpoints (`git.rs`, `worktree.rs`, `gitdiff.rs`,
//! `checkpoint.rs`): the pure parsers, then each operation against a real
//! repository in a temp directory.

use super::*;
use crate::checkpoint;
use crate::git::{commit_id, Git};
use crate::gitdiff::{self, DiffEnd, DiffOptions, DiffPlan, DiffScope};
use crate::worktree::{self, parse_include_line, parse_worktree_list, validate_worktree_name};

/// A repository with one commit on `main`, an ignored `.env`, and a private
/// worktree root beside it.
pub(crate) struct TestRepo {
    _dir: tempfile::TempDir,
    pub(crate) repo: PathBuf,
    pub(crate) worktrees: PathBuf,
}

impl TestRepo {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let base = crate::git::plain_canonical(dir.path()).expect("canonical temp dir");
        let repo = base.join("app");
        let worktrees = base.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&worktrees).unwrap();
        let test = Self {
            _dir: dir,
            repo,
            worktrees,
        };
        test.git(&["init", "--quiet", "--initial-branch=main"]);
        test.git(&["config", "user.name", "Test"]);
        test.git(&["config", "user.email", "test@example.invalid"]);
        test.git(&["config", "commit.gpgsign", "false"]);
        test.write(".gitignore", ".env\nbuild/\n");
        test.write("README.md", "hello\n");
        test.write("src/lib.txt", "one\ntwo\nthree\n");
        test.git(&["add", "--all"]);
        test.git(&["commit", "--quiet", "-m", "initial"]);
        test.write(".env", "SECRET=1\n");
        test
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        Git::at(&self.repo)
            .run(args)
            .unwrap_or_else(|error| panic!("git {args:?}: {error}"))
    }

    pub(crate) fn write(&self, relative: &str, content: &str) {
        let path = self.repo.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.repo.join(relative)).unwrap()
    }
}

#[test]
fn worktree_names_reject_anything_unsafe_in_a_path_or_branch() {
    for good in ["fix-login", "feature_2", "v1.2", "A"] {
        assert_eq!(validate_worktree_name(good), Ok(good));
    }
    assert_eq!(validate_worktree_name("  padded  "), Ok("padded"));
    for bad in [
        "",
        " ",
        ".hidden",
        "-flag",
        "a/b",
        "a\\b",
        "a b",
        "a..b",
        "x.lock",
        "dot.",
        "é",
        &"n".repeat(65),
    ] {
        assert!(validate_worktree_name(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn worktree_list_porcelain_parses_every_record_shape() {
    let text = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\n\
                worktree /wt/one\nHEAD def\nbranch refs/heads/feat/x\nlocked reason\n\n\
                worktree /wt/two\nHEAD 123\ndetached\nprunable gitdir file points to non-existent location\n";
    let entries = parse_worktree_list(text);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].path, "/repo");
    assert_eq!(entries[0].branch.as_deref(), Some("main"));
    assert_eq!(entries[1].branch.as_deref(), Some("feat/x"));
    assert!(entries[1].locked && !entries[1].prunable);
    assert_eq!(entries[2].branch, None);
    assert!(entries[2].prunable);
    assert!(parse_worktree_list("worktree /bare\nbare\n")[0].bare);
    assert!(parse_worktree_list("").is_empty());
}

#[test]
fn worktreeinclude_lines_accept_only_literal_paths_inside_the_repo() {
    assert_eq!(parse_include_line(""), None);
    assert_eq!(parse_include_line("  # comment"), None);
    assert_eq!(parse_include_line(".env"), Some(Ok(PathBuf::from(".env"))));
    assert_eq!(
        parse_include_line("config/local/"),
        Some(Ok(PathBuf::from("config/local")))
    );
    for bad in [
        "../outside",
        "/etc/passwd",
        "*.env",
        "!keep",
        ".git/config",
        "a/../b",
        "a/.git",
        "a/.Git/config",
    ] {
        assert!(
            matches!(parse_include_line(bad), Some(Err(_))),
            "accepted {bad:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn worktreeinclude_rejects_linked_sources_destinations_and_manifests() {
    use std::os::unix::fs::symlink;
    let test = TestRepo::new();
    let outside = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("fixture"), "external").unwrap();
    symlink(outside.path(), test.repo.join("outside")).unwrap();
    test.write("build/config/settings", "local");
    test.write("build/sub/valid", "valid");
    symlink(outside.path(), test.repo.join("build/sub/link")).unwrap();
    symlink(outside.path(), target.path().join("build")).unwrap();
    symlink(outside.path().join("missing"), target.path().join(".env")).unwrap();
    test.write(
        ".worktreeinclude",
        "outside/fixture\nbuild/config/settings\n.env\n",
    );
    let (copied, skipped) = worktree::copy_included(&test.repo, target.path());
    assert!(copied.is_empty());
    assert_eq!(skipped.len(), 3);
    assert!(skipped[..2]
        .iter()
        .all(|s| s.reason.contains("symbolic link")));
    assert!(!outside.path().join("config").exists());
    assert!(!outside.path().join("missing").exists());
    assert!(!target.path().join("outside").exists());

    let clean = tempfile::tempdir().unwrap();
    test.write(".worktreeinclude", "build/sub\n");
    let (copied, skipped) = worktree::copy_included(&test.repo, clean.path());
    assert_eq!(copied, ["build/sub"]);
    assert!(skipped.is_empty());
    assert!(clean.path().join("build/sub/valid").is_file());
    assert!(!clean.path().join("build/sub/link").exists());

    fs::remove_file(test.repo.join(".worktreeinclude")).unwrap();
    fs::write(outside.path().join("manifest"), ".env\n").unwrap();
    symlink(
        outside.path().join("manifest"),
        test.repo.join(".worktreeinclude"),
    )
    .unwrap();
    let (copied, skipped) = worktree::copy_included(&test.repo, clean.path());
    assert!(copied.is_empty());
    assert_eq!(skipped[0].path, ".worktreeinclude");
    assert!(!clean.path().join(".env").exists());
}

#[test]
fn worktree_create_cuts_a_branch_outside_the_repo_and_copies_ignored_files() {
    let test = TestRepo::new();
    test.write("build/out.bin", "artifact");
    test.write(
        ".worktreeinclude",
        "# local config\n.env\nbuild\nREADME.md\nmissing.txt\n../escape\n*.pem\n",
    );
    test.git(&["add", ".worktreeinclude"]);
    test.git(&["commit", "--quiet", "-m", "include list"]);

    let created = worktree::create(&test.worktrees, &test.repo, "fix-login", None, None)
        .expect("create worktree");
    let path = PathBuf::from(&created.worktree.path);
    assert!(path.starts_with(&test.worktrees), "{}", path.display());
    assert!(!path.starts_with(&test.repo));
    assert_eq!(path.file_name().unwrap(), "fix-login");
    assert!(path
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("app-"));
    assert_eq!(created.worktree.branch.as_deref(), Some("fix-login"));
    assert_eq!(created.worktree.base.as_deref(), Some("main"));
    assert!(created.branch_created);
    assert!(created.worktree.managed && !created.worktree.main);
    assert_eq!(
        created.worktree.head,
        commit_id(&test.repo, "HEAD").unwrap()
    );

    // Tracked content is checked out; ignored paths listed are copied.
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "hello\n"
    );
    assert_eq!(fs::read_to_string(path.join(".env")).unwrap(), "SECRET=1\n");
    assert_eq!(
        fs::read_to_string(path.join("build/out.bin")).unwrap(),
        "artifact"
    );
    assert_eq!(created.copied, vec![".env", "build"]);
    let skipped: HashMap<_, _> = created
        .skipped
        .iter()
        .map(|skip| (skip.path.as_str(), skip.reason.as_str()))
        .collect();
    assert_eq!(skipped["README.md"], "is not ignored by git");
    assert_eq!(skipped["missing.txt"], "does not exist in the repository");
    assert!(skipped["../escape"].contains("relative path inside the repository"));
    assert!(skipped["*.pem"].contains("patterns are not supported"));
    // The copies are ignored there too, so the new worktree starts clean.
    assert!(!created.worktree.dirty);

    // The new branch does not track the base: a bare `git push` cannot land on it.
    assert!(Git::at(&path)
        .run(["rev-parse", "--abbrev-ref", "fix-login@{upstream}"])
        .is_err());
    assert_eq!(
        test.git(&["config", "--get", "branch.fix-login.sgian-base"]),
        "main"
    );

    let again = worktree::create(&test.worktrees, &test.repo, "fix-login", None, None);
    assert!(again.unwrap_err().contains("already exists"));
    let bad_base = worktree::create(&test.worktrees, &test.repo, "other", None, Some("nope"));
    assert!(bad_base.unwrap_err().contains("does not name a commit"));
    assert!(!test.git(&["branch", "--list", "other"]).contains("other"));
}

#[test]
fn worktree_create_checks_out_an_existing_branch_and_honours_base() {
    let test = TestRepo::new();
    test.git(&["branch", "release"]);
    test.write("README.md", "second\n");
    test.git(&["commit", "--quiet", "-am", "second"]);
    let first = commit_id(&test.repo, "release").unwrap();

    let existing = worktree::create(&test.worktrees, &test.repo, "rel", Some("release"), None)
        .expect("existing branch");
    assert!(!existing.branch_created);
    assert_eq!(existing.worktree.head, first);
    assert_eq!(existing.worktree.base, None);
    let refused = worktree::create(
        &test.worktrees,
        &test.repo,
        "rel2",
        Some("release"),
        Some("main"),
    );
    assert!(refused
        .unwrap_err()
        .contains("--base only applies to a new branch"));

    let based = worktree::create(
        &test.worktrees,
        &test.repo,
        "hotfix",
        Some("fix/hot"),
        Some("release"),
    )
    .expect("new branch from base");
    assert_eq!(based.worktree.branch.as_deref(), Some("fix/hot"));
    assert_eq!(based.worktree.base.as_deref(), Some("release"));
    assert_eq!(based.worktree.head, first);

    let invalid = worktree::create(&test.worktrees, &test.repo, "bad", Some("a..b"), None);
    assert!(invalid.unwrap_err().contains("not a valid branch name"));
}

#[test]
fn worktree_list_and_remove_protect_uncommitted_work_and_unmerged_branches() {
    let test = TestRepo::new();
    let merged = worktree::create(&test.worktrees, &test.repo, "merged", None, None).unwrap();
    let busy = worktree::create(&test.worktrees, &test.repo, "busy", None, None).unwrap();
    let busy_path = PathBuf::from(&busy.worktree.path);
    fs::write(busy_path.join("new.txt"), "work in progress").unwrap();
    // A worktree made by hand, outside the managed root.
    let manual = test.worktrees.join("manual");
    test.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "manual",
        manual.to_str().unwrap(),
    ]);

    // Listing works from inside a worktree as well as from the main checkout.
    let listed = worktree::list(&test.worktrees, &busy_path).unwrap();
    assert_eq!(listed.len(), 4);
    assert!(listed[0].main && !listed[0].managed && listed[0].name.is_none());
    assert_eq!(listed[0].path, test.repo.to_string_lossy());
    let by_name = |name: &str| {
        listed
            .iter()
            .find(|w| w.name.as_deref() == Some(name))
            .unwrap()
    };
    assert!(by_name("busy").dirty && by_name("busy").managed);
    assert!(!by_name("merged").dirty);
    let manual_entry = listed
        .iter()
        .find(|w| w.branch.as_deref() == Some("manual"))
        .unwrap();
    assert!(!manual_entry.managed && manual_entry.name.is_none());

    // A hand-made worktree is not ours to remove.
    assert!(
        worktree::remove(&test.worktrees, &test.repo, "manual", true, false)
            .unwrap_err()
            .contains("no worktree named 'manual'")
    );

    let refused = worktree::remove(&test.worktrees, &test.repo, "busy", false, true);
    assert!(refused
        .unwrap_err()
        .contains("uncommitted changes or untracked files"));
    assert!(busy_path.join("new.txt").exists());

    // Commit on the branch: it is now unmerged, so removal keeps the branch.
    Git::at(&busy_path).run(["add", "--all"]).unwrap();
    Git::at(&busy_path)
        .run([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "wip",
        ])
        .unwrap();
    let removed = worktree::remove(&test.worktrees, &busy_path, "busy", false, true).unwrap();
    assert!(!busy_path.exists());
    assert!(!removed.branch_deleted);
    assert!(removed.branch_kept.unwrap().contains("not fully merged"));
    assert!(test.git(&["branch", "--list", "busy"]).contains("busy"));

    // A branch with nothing of its own is deleted, with its recorded base.
    let removed = worktree::remove(&test.worktrees, &test.repo, "merged", false, true).unwrap();
    assert!(removed.branch_deleted && removed.branch_kept.is_none());
    assert_eq!(removed.path, merged.worktree.path);
    assert!(test.git(&["branch", "--list", "merged"]).is_empty());
    assert!(Git::at(&test.repo)
        .run(["config", "--get", "branch.merged.sgian-base"])
        .is_err());

    // --force discards uncommitted work.
    let scrap = worktree::create(&test.worktrees, &test.repo, "scrap", None, None).unwrap();
    fs::write(Path::new(&scrap.worktree.path).join("junk"), "x").unwrap();
    let removed = worktree::remove(&test.worktrees, &test.repo, "scrap", true, false).unwrap();
    assert!(removed.forced && !Path::new(&scrap.worktree.path).exists());
    assert!(test.git(&["branch", "--list", "scrap"]).contains("scrap"));
}

#[test]
fn diff_parsers_handle_renames_binaries_and_odd_names() {
    let files = gitdiff::parse_name_status(
        "M\0a.txt\0R087\0old name.txt\0new name.txt\0A\0dir/b\0D\0gone\0",
    );
    assert_eq!(files.len(), 4);
    assert_eq!(
        (files[0].status, files[0].path.as_str()),
        ("modified", "a.txt")
    );
    assert_eq!(files[1].status, "renamed");
    assert_eq!(files[1].old_path.as_deref(), Some("old name.txt"));
    assert_eq!(files[1].path, "new name.txt");
    assert_eq!(files[2].status, "added");
    assert_eq!(files[3].status, "deleted");
    assert!(gitdiff::parse_name_status("").is_empty());

    let rows: Vec<_> = gitdiff::parse_numstat(
        "3\t1\ta.txt\0-\t-\timage.png\x002\t0\t\0old name.txt\0new name.txt\0",
    )
    .collect();
    assert_eq!(
        rows,
        vec![
            ("a.txt", Some(3), Some(1)),
            ("image.png", None, None),
            ("new name.txt", Some(2), Some(0)),
        ]
    );

    let mut text = "aé".repeat(10);
    assert!(gitdiff::truncate_at_char(&mut text, 4));
    assert_eq!(text, "aéa");
    assert!(!gitdiff::truncate_at_char(&mut text, 100));
    assert_eq!(DiffScope::parse("branch"), Some(DiffScope::Branch));
    assert_eq!(DiffScope::parse("everything"), None);
}

#[test]
fn capped_diff_counts_all_rows_and_matches_reordered_paths() {
    use std::fmt::Write;
    let n = gitdiff::DIFF_MAX_FILES + 100;
    let (mut names, mut stats) = (String::new(), String::new());
    for i in 0..n {
        write!(names, "M\0file{i}\0").unwrap();
        write!(stats, "{}\t1\tfile{}\0", n - i, n - i - 1).unwrap();
    }
    let (files, truncated, added, deleted) = gitdiff::summarize(&names, &stats);
    assert!(truncated);
    assert_eq!(files.len(), gitdiff::DIFF_MAX_FILES);
    assert_eq!(files.first().unwrap().additions, Some(1));
    assert_eq!(files.last().unwrap().additions, Some(files.len() as u64));
    assert_eq!(added, (n * (n + 1) / 2) as u64);
    assert_eq!(deleted, n as u64);
}

// Git quotes this control character as four bytes. A modest Unix fixture
// therefore crosses the real 8 MiB status/ls-tree limit without allocating
// thousands of different blobs or changing the process-wide capture limit.
#[cfg(unix)]
fn populate_large_index(dir: &Path) {
    use std::io::{BufWriter, Write};
    use std::process::{Command, Stdio};
    let blob = Git::at(dir).run(["rev-parse", "HEAD:README.md"]).unwrap();
    let mut command = Command::new("git");
    for name in crate::git::REDIRECTING_ENV {
        command.env_remove(name);
    }
    let mut child = command
        .current_dir(dir)
        .args(["update-index", "-z", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = BufWriter::new(child.stdin.take().unwrap());
    let prefix = "\x01".repeat(235);
    for n in 0..9_000 {
        write!(input, "100644 {blob}\t{prefix}{n:05}\0").unwrap();
    }
    input.flush().unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[cfg(unix)]
#[test]
fn refused_removal_preserves_checkpoints_on_large_or_failed_status() {
    let test = TestRepo::new();
    let server = DaemonServer::with_config(
        test.repo.clone(),
        test.worktrees.join("data"),
        Config {
            worktree_dir: Some(test.worktrees.display().to_string()),
            ..Config::default()
        },
    )
    .unwrap();
    let busy = worktree::create(&test.worktrees, &test.repo, "busy", None, None).unwrap();
    let path = PathBuf::from(&busy.worktree.path);
    fs::write(path.join("new.txt"), "in progress").unwrap();
    let saved = checkpoint::create(&path, "save").unwrap().checkpoint;
    let assert_refused = || {
        let err = server
            .handle_worktree_remove(None, "busy", false, false)
            .unwrap_err();
        assert!(err.contains("uncommitted changes"), "{err}");
        assert_eq!(checkpoint::resolve(&path, "1").unwrap(), saved);
        assert_eq!(
            fs::read_to_string(path.join("new.txt")).unwrap(),
            "in progress"
        );
    };
    populate_large_index(&path);
    let git = Git::at(&path);
    assert!(git
        .run(["status", "--porcelain"])
        .unwrap_err()
        .contains("byte limit"));
    assert!(git.dirty().unwrap());
    assert_refused();
    fs::write(git.git_dir().unwrap().join("index"), b"corrupt").unwrap();
    assert!(git.dirty().is_err());
    assert_refused();
}

#[cfg(unix)]
#[test]
fn checkpoint_deadline_includes_ref_listing_after_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let test = TestRepo::new();
    let bin = tempfile::tempdir().unwrap();
    let wrapper = bin.path().join("git");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
export PATH="$ORIGINAL_PATH"
case " $* " in
    *" for-each-ref "*) touch "$MARKER"; sleep 15 ;;
esac
exec git "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = bin.path().join("listed");
    let git = Git::at(&test.repo)
        .env("ORIGINAL_PATH", std::env::var_os("PATH").unwrap())
        .env("PATH", bin.path())
        .env("MARKER", &marker)
        .deadline(Some(Instant::now() + Duration::from_secs(2)));
    let error = checkpoint::create_in(&git, &test.repo, "late").unwrap_err();
    assert!(marker.exists(), "{error}");
    assert!(error.contains(crate::git::GIT_TIMED_OUT), "{error}");
    assert!(checkpoint::list(&test.repo).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn checkpoint_restore_handles_trees_larger_than_the_output_limit() {
    let test = TestRepo::new();
    checkpoint::create(&test.repo, "target").unwrap();
    let reference = test.git(&["for-each-ref", "--format=%(refname)", "refs/sgian"]);
    populate_large_index(&test.repo);
    let tree = test.git(&["write-tree"]);
    let commit = test.git(&["commit-tree", &tree, "-m", "large"]);
    test.git(&["update-ref", &reference, &commit]);
    test.git(&["read-tree", "HEAD"]);
    test.write("since.txt", "new");
    assert!(Git::at(&test.repo)
        .run(["ls-tree", "--name-only", &commit])
        .unwrap_err()
        .contains("byte limit"));
    let restored = checkpoint::restore(&test.repo, "1").unwrap();
    assert_eq!(restored.removed, ["since.txt"]);
    assert_eq!(
        test.read(&format!("{}08999", "\x01".repeat(235))),
        "hello\n"
    );
    assert_eq!(
        test.git(&["show", &format!("{}:since.txt", restored.undo.commit)]),
        "new"
    );
}

#[test]
fn git_removal_refusal_after_clean_status_keeps_the_checkpoint_series() {
    let test = TestRepo::new();
    let server = DaemonServer::with_config(
        test.repo.clone(),
        test.worktrees.join("data"),
        Config {
            worktree_dir: Some(test.worktrees.display().to_string()),
            ..Config::default()
        },
    )
    .unwrap();
    let linked = worktree::create(&test.worktrees, &test.repo, "linked", None, None).unwrap();
    let path = PathBuf::from(linked.worktree.path);
    fs::write(path.join("draft"), "only in this checkpoint").unwrap();
    let saved = checkpoint::create(&path, "draft").unwrap().checkpoint;
    fs::remove_file(path.join("draft")).unwrap();
    // Git itself refuses a linked checkout containing submodule metadata,
    // even when its index is clean. No remote or hook is involved.
    let git = Git::at(&path);
    fs::create_dir_all(git.git_dir().unwrap().join("modules/fixture")).unwrap();
    assert!(!git.dirty().unwrap());
    let err = server
        .handle_worktree_remove(None, "linked", false, false)
        .unwrap_err();
    assert!(err.contains("could not remove worktree"), "{err}");
    assert_eq!(checkpoint::list(&path).unwrap(), [saved]);
}

#[test]
fn restore_refuses_newly_ignored_work_before_removing_anything() {
    let test = TestRepo::new();
    test.write("draft", "old");
    checkpoint::create(&test.repo, "before ignore").unwrap();
    test.write(".gitignore", ".env\ndraft\n");
    test.write("draft", "private newer work");
    test.write("later", "keep this too");
    assert_eq!(test.git(&["check-ignore", "draft"]), "draft");
    let index = test.git(&["write-tree"]);
    let err = checkpoint::restore(&test.repo, "1").unwrap_err();
    assert!(err.contains("ignored") && err.contains("draft"), "{err}");
    assert_eq!(test.read("draft"), "private newer work");
    assert_eq!(test.read("later"), "keep this too");
    assert_eq!(test.read(".gitignore"), ".env\ndraft\n");
    assert_eq!(test.git(&["write-tree"]), index);
    let undo = checkpoint::resolve(&test.repo, "latest").unwrap();
    assert_eq!(undo.id, 2);
    assert!(test
        .git(&["ls-tree", &undo.commit, "--", "draft"])
        .is_empty());
}

#[test]
fn refused_restore_keeps_the_oldest_target_at_the_retention_limit() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let test = TestRepo::new();
    test.write("draft", "original");
    let target = checkpoint::create(&test.repo, "oldest").unwrap().checkpoint;
    let prefix = checkpoint::scope_prefix(&test.repo);
    let mut command = Command::new("git");
    for key in crate::git::REDIRECTING_ENV {
        command.env_remove(key);
    }
    let mut update = command
        .current_dir(&test.repo)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = update.stdin.take().unwrap();
    for id in 2..=checkpoint::CHECKPOINT_MAX_PER_SCOPE {
        writeln!(input, "create {prefix}{id:08} {}", target.commit).unwrap();
    }
    drop(input);
    assert!(update.wait().unwrap().success());
    test.write(".gitignore", ".env\ndraft\n");
    test.write("draft", "keep");
    let request = DaemonRequest::CheckpointRestore {
        target: GitTarget::default(),
        id: "1".into(),
    };
    assert!(client_timeout(&request) > checkpoint::RESTORE_TIMEOUT);
    assert!(checkpoint::restore_before(&test.repo, "1", Instant::now())
        .unwrap_err()
        .contains(crate::git::GIT_TIMED_OUT));
    assert_eq!(
        checkpoint::list(&test.repo).unwrap().len(),
        checkpoint::CHECKPOINT_MAX_PER_SCOPE
    );
    assert!(checkpoint::restore(&test.repo, "1")
        .unwrap_err()
        .contains("ignored"));
    assert_eq!(test.read("draft"), "keep");
    assert_eq!(checkpoint::resolve(&test.repo, "1").unwrap(), target);
    fs::remove_file(test.repo.join("draft")).unwrap();
    checkpoint::restore(&test.repo, "1").unwrap();
    assert_eq!(test.read("draft"), "original");
}

#[test]
fn restore_protects_ignored_ancestors_and_descendants_in_file_directory_swaps() {
    let test = TestRepo::new();
    test.write("draft/note", "nested");
    checkpoint::create(&test.repo, "directory").unwrap();
    fs::remove_file(test.repo.join("draft/note")).unwrap();
    fs::remove_dir(test.repo.join("draft")).unwrap();
    test.write("draft", "flat");
    test.write(".gitignore", ".env\ndraft\n");
    test.write("later", "keep");
    assert!(checkpoint::restore(&test.repo, "1")
        .unwrap_err()
        .contains("ignored"));
    assert_eq!(test.read("draft"), "flat");
    assert_eq!(test.read("later"), "keep");

    // The same type change is safe when every displaced file has an undo copy.
    test.write(".gitignore", ".env\n");
    let flat = checkpoint::restore(&test.repo, "1").unwrap().undo;
    assert_eq!(test.read("draft/note"), "nested");
    test.write("draft/.env", "private");
    assert!(checkpoint::restore(&test.repo, &flat.id.to_string())
        .unwrap_err()
        .contains("ignored"));
    assert_eq!(test.read("draft/.env"), "private");
    assert_eq!(test.read("draft/note"), "nested");
    fs::remove_file(test.repo.join("draft/.env")).unwrap();
    fs::create_dir(test.repo.join("draft/build")).unwrap();
    assert!(checkpoint::restore(&test.repo, &flat.id.to_string())
        .unwrap_err()
        .contains("ignored"));
    assert!(test.repo.join("draft/build").is_dir());
    fs::remove_dir(test.repo.join("draft/build")).unwrap();
    checkpoint::restore(&test.repo, &flat.id.to_string()).unwrap();
    assert_eq!(test.read("draft"), "flat");
}

#[cfg(unix)]
#[test]
fn restore_never_follows_an_ignored_symlink() {
    let test = TestRepo::new();
    test.write("d/note", "old");
    checkpoint::create(&test.repo, "before link").unwrap();
    let outside = test.worktrees.join("outside");
    fs::rename(test.repo.join("d"), &outside).unwrap();
    fs::write(outside.join("note"), "keep").unwrap();
    std::os::unix::fs::symlink(&outside, test.repo.join("d")).unwrap();
    test.write(".gitignore", ".env\nd\n");
    assert!(checkpoint::restore(&test.repo, "1")
        .unwrap_err()
        .contains("ignored"));
    assert!(test.repo.join("d").is_symlink());
    assert_eq!(test.read("d/note"), "keep");
}

#[test]
fn checkpoint_restore_keeps_undo_and_count_when_removed_paths_exceed_a_frame() {
    let test = TestRepo::new();
    checkpoint::create(&test.repo, "target").unwrap();
    test.write("later", "new");
    let mut restored = checkpoint::restore(&test.repo, "1").unwrap();
    assert_eq!(restored.removed, ["later"]);
    assert_eq!(restored.removed_count, 1);
    let paths: Vec<_> = (0..41_500).map(|n| format!("{n:0200}")).collect();
    assert!(crate::frame::encode(&paths).is_err());
    (restored.removed, restored.removed_count) =
        checkpoint::removal_summary(paths.iter().map(String::as_str));
    assert_eq!(restored.removed_count, paths.len());
    assert!(!restored.removed.is_empty() && restored.removed.len() < paths.len());
    assert_eq!(&paths[..restored.removed.len()], restored.removed);
    let reply = json!({"ok": true, "result": restored});
    assert_eq!(reply["result"]["undo"]["id"], 2);
    assert_eq!(reply["result"]["removed_count"], 41_500);
    crate::frame::encode(&reply).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn restore_refuses_lossy_paths_before_deleting_files() {
    use std::os::unix::ffi::OsStrExt;
    let test = TestRepo::new();
    checkpoint::create(&test.repo, "target").unwrap();
    let invalid = test.repo.join(std::ffi::OsStr::from_bytes(b"bad-\xff"));
    fs::write(&invalid, "keep").unwrap();
    test.write("bad-\u{fffd}", "distinct");
    let err = checkpoint::restore(&test.repo, "1").unwrap_err();
    assert!(err.contains("invalid UTF-8"), "{err}");
    assert_eq!(test.read("bad-\u{fffd}"), "distinct");
    assert_eq!(fs::read_to_string(invalid).unwrap(), "keep");
}

#[test]
fn failed_checkpoint_preflight_preserves_new_files_and_identifies_undo() {
    let test = TestRepo::new();
    test.write("README.md", "target");
    let saved = checkpoint::create(&test.repo, "target").unwrap();
    let tree = test.git(&[
        "rev-parse",
        &format!("{}^{{tree}}", saved.checkpoint.commit),
    ]);
    test.write("README.md", "current");
    test.write("new.txt", "keep");
    // Drop the target tree object only in this disposable repository.
    let objects = test.repo.join(".git/objects");
    fs::remove_file(objects.join(&tree[..2]).join(&tree[2..])).unwrap();
    let error = checkpoint::restore(&test.repo, "1").unwrap_err();
    assert!(error.contains("Undo checkpoint: 2"), "{error}");
    assert_eq!(test.read("new.txt"), "keep");
    assert_eq!(test.read("README.md"), "current");
}

fn diff(test: &TestRepo, dir: &Path, scope: DiffScope) -> gitdiff::DiffResult {
    let _ = test;
    let git = Git::at(dir);
    let plan = gitdiff::plan_scope(&git, scope, None).expect("plan");
    gitdiff::run(&git, &plan, &DiffOptions::default()).expect("diff")
}

#[test]
fn diff_scopes_include_untracked_files_without_touching_the_index() {
    let test = TestRepo::new();
    test.write("README.md", "hello\nworld\n");
    test.write("src/lib.txt", "one\nthree\n");
    test.git(&["add", "src/lib.txt"]);
    test.write("notes/new file.txt", "fresh\nlines\n");
    fs::write(test.repo.join("blob.bin"), [0u8, 159, 146, 150, 0, 1]).unwrap();
    let status_before = test.git(&["status", "--porcelain"]);

    let all = diff(&test, &test.repo, DiffScope::Uncommitted);
    assert_eq!(all.scope, "uncommitted");
    assert_eq!(all.branch.as_deref(), Some("main"));
    assert_eq!(all.root, test.repo.to_string_lossy());
    assert_eq!(all.from, Some(commit_id(&test.repo, "HEAD").unwrap()));
    let by_path: HashMap<_, _> = all.files.iter().map(|f| (f.path.as_str(), f)).collect();
    assert_eq!(by_path.len(), 4, "{:?}", all.files);
    assert_eq!(by_path["README.md"].status, "modified");
    assert_eq!(
        (
            by_path["README.md"].additions,
            by_path["README.md"].deletions
        ),
        (Some(1), Some(0))
    );
    assert_eq!(by_path["src/lib.txt"].deletions, Some(1));
    assert_eq!(by_path["notes/new file.txt"].status, "added");
    assert_eq!(by_path["notes/new file.txt"].additions, Some(2));
    assert!(by_path["blob.bin"].binary && by_path["blob.bin"].additions.is_none());
    assert_eq!((all.additions, all.deletions), (3, 1));
    assert!(all.patch.contains("+world"));
    assert!(all.patch.contains("+fresh"));
    assert!(all.patch.contains("-two"));
    assert!(!all.truncated);
    // The ignored `.env` never appears.
    assert!(!by_path.contains_key(".env") && !all.patch.contains("SECRET"));

    let staged = diff(&test, &test.repo, DiffScope::Staged);
    assert_eq!(staged.files.len(), 1);
    assert_eq!(staged.files[0].path, "src/lib.txt");

    let unstaged = diff(&test, &test.repo, DiffScope::Unstaged);
    let mut paths: Vec<_> = unstaged.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, vec!["README.md", "blob.bin", "notes/new file.txt"]);
    assert_eq!(unstaged.from, None);

    // The user's index and working tree are exactly as they were, and no
    // scratch index is left behind.
    assert_eq!(test.git(&["status", "--porcelain"]), status_before);
    let leftovers: Vec<_> = fs::read_dir(test.repo.join(".git"))
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("sgian-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // One path, and the summary alone.
    let git = Git::at(&test.repo);
    let plan = gitdiff::plan_scope(&git, DiffScope::Uncommitted, None).unwrap();
    let one = gitdiff::run(
        &git,
        &plan,
        &DiffOptions {
            path: Some("README.md"),
            stat_only: true,
        },
    )
    .unwrap();
    assert_eq!(one.files.len(), 1);
    assert!(one.patch.is_empty());
    for bad in ["../x", "/abs", "-flag", ":(top)x", ""] {
        let options = DiffOptions {
            path: Some(bad),
            stat_only: true,
        };
        assert!(
            gitdiff::run(&git, &plan, &options).is_err(),
            "accepted {bad:?}"
        );
    }
}

#[test]
fn branch_diff_measures_a_worktree_against_its_recorded_base() {
    let test = TestRepo::new();
    let created = worktree::create(&test.worktrees, &test.repo, "feature", None, None).unwrap();
    let path = PathBuf::from(&created.worktree.path);
    // The base moves on after the branch was cut: not part of the branch diff.
    test.write("README.md", "hello\nfrom main\n");
    test.git(&["commit", "--quiet", "-am", "main moves"]);

    fs::write(path.join("src/lib.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    Git::at(&path)
        .run([
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "--quiet",
            "-am",
            "add four",
        ])
        .unwrap();
    fs::rename(path.join("README.md"), path.join("GUIDE.md")).unwrap();
    fs::write(path.join("draft.txt"), "untracked\n").unwrap();

    let branch = diff(&test, &path, DiffScope::Branch);
    assert_eq!(branch.scope, "branch");
    assert_eq!(branch.base.as_deref(), Some("main"));
    assert_eq!(branch.branch.as_deref(), Some("feature"));
    assert_eq!(branch.from.as_deref(), Some(created.worktree.head.as_str()));
    let by_path: HashMap<_, _> = branch.files.iter().map(|f| (f.path.as_str(), f)).collect();
    assert_eq!(by_path["src/lib.txt"].additions, Some(1));
    assert_eq!(by_path["draft.txt"].status, "added");
    assert_eq!(by_path["GUIDE.md"].status, "renamed");
    assert_eq!(by_path["GUIDE.md"].old_path.as_deref(), Some("README.md"));
    assert!(!branch.patch.contains("from main"));

    // Uncommitted leaves the committed change out.
    let uncommitted = diff(&test, &path, DiffScope::Uncommitted);
    assert!(uncommitted.files.iter().all(|f| f.path != "src/lib.txt"));

    let git = Git::at(&path);
    let explicit = gitdiff::plan_scope(&git, DiffScope::Branch, Some("feature")).unwrap();
    assert_eq!(explicit.from, Some(commit_id(&path, "HEAD").unwrap()));
    assert!(gitdiff::plan_scope(&git, DiffScope::Branch, Some("nope")).is_err());
}

#[test]
fn diff_works_before_the_first_commit() {
    let dir = tempfile::tempdir().unwrap();
    let repo = crate::git::plain_canonical(dir.path()).unwrap();
    Git::at(&repo).run(["init", "--quiet"]).unwrap();
    fs::write(repo.join("first.txt"), "a\nb\n").unwrap();
    let git = Git::at(&repo);
    let plan = gitdiff::plan_scope(&git, DiffScope::Uncommitted, None).unwrap();
    let result = gitdiff::run(&git, &plan, &DiffOptions::default()).unwrap();
    assert_eq!(result.files.len(), 1);
    assert_eq!(result.files[0].status, "added");
    assert_eq!(result.additions, 2);

    let outside = tempfile::tempdir().unwrap();
    assert!(gitdiff::plan_scope(&Git::at(outside.path()), DiffScope::Uncommitted, None).is_err());
}

#[test]
fn checkpoints_capture_restore_and_undo_without_touching_branch_or_index() {
    let test = TestRepo::new();
    let head = commit_id(&test.repo, "HEAD").unwrap();
    test.write("draft.txt", "v1\n");
    test.git(&["add", "README.md"]);

    let first = checkpoint::create(&test.repo, "before:\n  the\tfirst turn").unwrap();
    assert_eq!(first.checkpoint.id, 1);
    assert!(!first.unchanged);
    assert_eq!(first.checkpoint.label, "before: the first turn");
    assert_eq!(first.root, test.repo.to_string_lossy());
    let same = checkpoint::create(&test.repo, "again").unwrap();
    assert!(same.unchanged);
    assert_eq!(same.checkpoint, first.checkpoint);

    // The turn: edit, create (one nested), delete; one ignored file changes too.
    test.write("README.md", "rewritten\n");
    test.write("draft.txt", "v2\n");
    test.write("deep/nested/added.txt", "new\n");
    fs::remove_file(test.repo.join("src/lib.txt")).unwrap();
    test.write(".env", "SECRET=2\n");
    let status_after_turn = test.git(&["status", "--porcelain"]);
    let second = checkpoint::create(&test.repo, "after the first turn").unwrap();
    assert_eq!(second.checkpoint.id, 2);

    // Nothing visible moved: same HEAD, same branch list, same status.
    assert_eq!(commit_id(&test.repo, "HEAD").unwrap(), head);
    assert_eq!(test.git(&["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(test.git(&["tag", "--list"]), "");
    assert_eq!(test.git(&["status", "--porcelain"]), status_after_turn);
    let listed = checkpoint::list(&test.repo).unwrap();
    assert_eq!(listed.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(listed[1].label, "after the first turn");
    assert!(listed[1].created_at_ms > 1_600_000_000_000);

    // The turn as a diff between its two checkpoints.
    let plan = DiffPlan {
        scope: "range".to_string(),
        base: None,
        from: Some(first.checkpoint.commit.clone()),
        to: DiffEnd::Commit(second.checkpoint.commit.clone()),
    };
    let turn = gitdiff::run(&Git::at(&test.repo), &plan, &DiffOptions::default()).unwrap();
    let mut changed: Vec<_> = turn
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.status))
        .collect();
    changed.sort();
    assert_eq!(
        changed,
        vec![
            ("README.md", "modified"),
            ("deep/nested/added.txt", "added"),
            ("draft.txt", "modified"),
            ("src/lib.txt", "deleted"),
        ]
    );
    assert_eq!(turn.to.as_deref(), Some(second.checkpoint.commit.as_str()));

    // Restore the first checkpoint.
    let restored = checkpoint::restore(&test.repo, "1").unwrap();
    assert_eq!(restored.restored.id, 1);
    assert_eq!(
        restored.undo.id, 2,
        "nothing changed since 2, so it is the undo point"
    );
    assert_eq!(restored.removed, vec!["deep/nested/added.txt"]);
    assert_eq!(test.read("README.md"), "hello\n");
    assert_eq!(test.read("draft.txt"), "v1\n");
    assert_eq!(test.read("src/lib.txt"), "one\ntwo\nthree\n");
    assert!(
        !test.repo.join("deep").exists(),
        "emptied directories are removed"
    );
    assert_eq!(
        test.read(".env"),
        "SECRET=2\n",
        "ignored files are never touched"
    );
    assert_eq!(commit_id(&test.repo, "HEAD").unwrap(), head);

    // Undo the restore.
    let undone = checkpoint::restore(&test.repo, &restored.undo.id.to_string()).unwrap();
    assert_eq!(test.read("README.md"), "rewritten\n");
    assert_eq!(test.read("deep/nested/added.txt"), "new\n");
    assert!(!test.repo.join("src/lib.txt").exists());
    // Checkpoint 2 has no `src/lib.txt`, so undoing removes it again.
    assert_eq!(undone.removed, vec!["src/lib.txt"]);
    assert_eq!(test.git(&["status", "--porcelain"]), status_after_turn);

    // The second restore saved the restored state as its own undo point.
    assert_eq!(undone.undo.id, 3);
    assert_eq!(checkpoint::resolve(&test.repo, "latest").unwrap().id, 3);
    assert!(checkpoint::resolve(&test.repo, "9").is_err());
    assert!(checkpoint::resolve(&test.repo, "HEAD").is_err());

    assert_eq!(checkpoint::clear(&test.repo).unwrap(), 3);
    assert!(checkpoint::list(&test.repo).unwrap().is_empty());
    assert_eq!(test.git(&["for-each-ref", "refs/sgian"]), "");
}

#[test]
fn checkpoints_are_per_worktree_and_work_before_the_first_commit() {
    let test = TestRepo::new();
    let created = worktree::create(&test.worktrees, &test.repo, "side", None, None).unwrap();
    let side = PathBuf::from(&created.worktree.path);
    fs::write(side.join("side.txt"), "side\n").unwrap();
    test.write("main.txt", "main\n");

    assert_eq!(checkpoint::create(&side, "side").unwrap().checkpoint.id, 1);
    assert_eq!(
        checkpoint::create(&test.repo, "main")
            .unwrap()
            .checkpoint
            .id,
        1
    );
    assert_eq!(checkpoint::list(&side).unwrap().len(), 1);
    assert_eq!(checkpoint::list(&side).unwrap()[0].label, "side");
    assert_eq!(checkpoint::list(&test.repo).unwrap()[0].label, "main");
    assert_ne!(
        checkpoint::scope_prefix(&side),
        checkpoint::scope_prefix(&test.repo)
    );

    let dir = tempfile::tempdir().unwrap();
    let fresh = crate::git::plain_canonical(dir.path()).unwrap();
    Git::at(&fresh).run(["init", "--quiet"]).unwrap();
    fs::write(fresh.join("a.txt"), "a\n").unwrap();
    let first = checkpoint::create(&fresh, "").unwrap();
    assert_eq!(first.checkpoint.label, "checkpoint");
    fs::write(fresh.join("a.txt"), "changed\n").unwrap();
    fs::write(fresh.join("b.txt"), "b\n").unwrap();
    checkpoint::restore(&fresh, "1").unwrap();
    assert_eq!(fs::read_to_string(fresh.join("a.txt")).unwrap(), "a\n");
    assert!(!fresh.join("b.txt").exists());
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn ctl_worktree_diff_and_checkpoint_parsers() {
    assert_eq!(
        parse_worktree_args(&args(&[])),
        Ok(WorktreeCommand::List { repo: None })
    );
    assert_eq!(
        parse_worktree_args(&args(&[
            "create",
            "fix",
            "--branch",
            "fix/login",
            "--base",
            "main",
            "--repo",
            "api"
        ])),
        Ok(WorktreeCommand::Create {
            name: "fix".into(),
            branch: Some("fix/login".into()),
            base: Some("main".into()),
            repo: Some("api".into()),
            skip_setup: false,
        })
    );
    assert_eq!(
        parse_worktree_args(&args(&["rm", "fix", "--force", "--delete-branch"])),
        Ok(WorktreeCommand::Remove {
            name: "fix".into(),
            force: true,
            delete_branch: true,
            repo: None,
        })
    );
    for bad in [
        vec!["create"],
        vec!["create", "a", "b"],
        vec!["create", "a", "--force"],
        vec!["remove"],
        vec!["remove", "a", "--base", "main"],
        vec!["list", "a"],
        vec!["prune"],
        vec!["create", "a", "--branch"],
    ] {
        assert!(
            parse_worktree_args(&args(&bad)).is_err(),
            "accepted {bad:?}"
        );
    }

    assert_eq!(parse_diff_args(&args(&[])), Ok(DiffArgs::default()));
    let parsed = parse_diff_args(&args(&[
        "--worktree",
        "fix",
        "--branch",
        "--base",
        "main",
        "--stat",
        "--",
        "src/a b.rs",
    ]))
    .unwrap();
    assert_eq!(parsed.target.worktree.as_deref(), Some("fix"));
    assert_eq!(parsed.scope, DiffScope::Branch);
    assert_eq!(parsed.base.as_deref(), Some("main"));
    assert!(parsed.stat);
    assert_eq!(parsed.path.as_deref(), Some("src/a b.rs"));
    let range = parse_diff_args(&args(&[
        "--pane", "pane-2", "--from", "3", "--to", "latest",
    ]))
    .unwrap();
    assert_eq!(
        (range.from.as_deref(), range.to.as_deref()),
        (Some("3"), Some("latest"))
    );
    assert_eq!(range.target.pane.as_deref(), Some("pane-2"));
    for bad in [
        vec!["--staged", "--branch"],
        vec!["--base", "main"],
        vec!["--to", "2"],
        vec!["--from", "1", "--staged"],
        vec!["src/a.rs"],
        vec!["--", "a", "b"],
        vec!["--pane"],
        vec!["--pane", "a", "--pane", "b"],
        vec!["--worktree", "--stat"],
    ] {
        assert!(parse_diff_args(&args(&bad)).is_err(), "accepted {bad:?}");
    }

    assert_eq!(
        parse_checkpoint_args(&args(&[])).unwrap().verb,
        CheckpointVerb::List
    );
    assert_eq!(
        parse_checkpoint_args(&args(&["--pane", "p"]))
            .unwrap()
            .target
            .pane
            .as_deref(),
        Some("p")
    );
    assert_eq!(
        parse_checkpoint_args(&args(&[
            "create",
            "-m",
            "before refactor",
            "--worktree",
            "fix"
        ]))
        .unwrap(),
        CheckpointArgs {
            verb: CheckpointVerb::Create {
                label: Some("before refactor".into())
            },
            target: TargetArgs {
                worktree: Some("fix".into()),
                ..TargetArgs::default()
            },
        }
    );
    assert_eq!(
        parse_checkpoint_args(&args(&["restore", "latest"]))
            .unwrap()
            .verb,
        CheckpointVerb::Restore {
            id: "latest".into()
        }
    );
    for bad in [
        vec!["restore"],
        vec!["restore", "1", "2"],
        vec!["create", "label"],
        vec!["list", "1"],
        vec!["clear", "1"],
        vec!["list", "--label", "x"],
        vec!["drop"],
    ] {
        assert!(
            parse_checkpoint_args(&args(&bad)).is_err(),
            "accepted {bad:?}"
        );
    }

    let new =
        parse_new_pane_args_with_spec(&args(&["--worktree", "fix", "--base", "main", "--agent"]))
            .unwrap();
    assert_eq!(new.worktree.as_deref(), Some("fix"));
    assert_eq!(new.base.as_deref(), Some("main"));
    assert!(new.agent && new.title.is_none());
    assert_eq!(
        parse_new_pane_args_with_spec(&args(&["--cwd", "/tmp"]))
            .unwrap()
            .cwd
            .as_deref(),
        Some("/tmp")
    );
    for bad in [
        vec!["--cwd", "/tmp", "--worktree", "fix"],
        vec!["--branch", "b"],
        vec!["--base", "main"],
        vec!["--worktree"],
        vec!["--cwd", "a", "--cwd", "b"],
    ] {
        assert!(
            parse_new_pane_args_with_spec(&args(&bad)).is_err(),
            "accepted {bad:?}"
        );
    }
}

#[test]
fn read_only_credentials_cannot_select_an_unrelated_git_repository() {
    let test = TestRepo::new();
    let other = TestRepo::new();
    other.write("other.txt", "private synthetic file\n");
    test.write("local.txt", "synthetic workspace file\n");
    let dir = tempfile::tempdir().unwrap();
    let server = DaemonServer::with_config(
        test.repo.clone(),
        dir.path().into(),
        Config {
            worktree_dir: Some(test.worktrees.display().to_string()),
            ..Config::default()
        },
    )
    .unwrap();
    let issued = server.handle_identity_issue("reader", &[], None).unwrap();
    let reader = server
        .identity_for_client_token(issued["token"].as_str().unwrap())
        .unwrap();
    let read = |value| server.handle_as(serde_json::from_value(value).unwrap(), None, &reader);
    for command in [
        "git_diff",
        "checkpoint_list",
        "git_branch_status",
        "pr_status",
        "worktree_list",
    ] {
        let input = if command == "worktree_list" {
            json!({"command": command, "repo": other.repo})
        } else {
            json!({"command": command, "target": {"repo": other.repo}})
        };
        assert!(
            read(input).unwrap_err().contains("read-only credential"),
            "{command}"
        );
    }
    for path in ["..", "nested/../other"] {
        assert!(read(json!({"command": "git_diff", "target": {"repo": path}})).is_err());
    }
    for target in [
        json!({}),
        json!({"repo": "."}),
        json!({"repo": test.repo}),
        json!({"pane_id": "pane-1"}),
    ] {
        let result = read(json!({"command": "git_diff", "target": target})).unwrap();
        assert!(result["patch"]
            .as_str()
            .unwrap()
            .contains("synthetic workspace file"));
    }
    worktree::create(&test.worktrees, &test.repo, "review", None, None).unwrap();
    read(json!({"command": "git_diff", "target": {"worktree": "review"}})).unwrap();
    let broad =
        serde_json::from_value(json!({"command": "git_diff", "target": {"repo": other.repo}}))
            .unwrap();
    let result = server
        .handle_as(broad, None, &ClientIdentity::root(IdentityPolicy::Required))
        .unwrap();
    assert!(result["patch"]
        .as_str()
        .unwrap()
        .contains("private synthetic file"));
}

#[test]
fn git_requests_have_the_right_scopes_and_wire_names() {
    let target = GitTarget::default();
    for read in [
        DaemonRequest::WorktreeList { repo: None },
        DaemonRequest::CheckpointList {
            target: target.clone(),
        },
        serde_json::from_value(json!({ "command": "git_diff" })).unwrap(),
    ] {
        assert_eq!(request_scope(&read), ClientScope::Read, "{read:?}");
    }
    for write in [
        serde_json::from_value(json!({ "command": "worktree_create", "name": "a" })).unwrap(),
        serde_json::from_value(json!({ "command": "worktree_remove", "name": "a" })).unwrap(),
        DaemonRequest::CheckpointCreate {
            target: target.clone(),
            label: None,
        },
        DaemonRequest::CheckpointRestore {
            target: target.clone(),
            id: "1".into(),
        },
        DaemonRequest::CheckpointClear { target },
    ] {
        assert_eq!(request_scope(&write), ClientScope::Write, "{write:?}");
    }
    // The defaults a minimal client can rely on.
    let diff: DaemonRequest = serde_json::from_value(json!({
        "command": "git_diff",
        "target": { "pane_id": "pane-2" },
        "scope": "branch",
    }))
    .unwrap();
    assert_eq!(
        diff,
        DaemonRequest::GitDiff {
            target: GitTarget {
                pane_id: Some("pane-2".into()),
                ..GitTarget::default()
            },
            scope: DiffScope::Branch,
            base: None,
            path: None,
            stat_only: false,
            from_checkpoint: None,
            to_checkpoint: None,
        }
    );
    // An older client's create_pane, without `cwd`, still parses.
    let create: DaemonRequest =
        serde_json::from_value(json!({ "command": "create_pane", "title": "t" })).unwrap();
    assert_eq!(
        create,
        DaemonRequest::CreatePane {
            title: Some("t".into()),
            profile: None,
            cwd: None
        }
    );

    assert!(Config {
        auto_checkpoint: Some("sometimes".into()),
        ..Config::default()
    }
    .validate()
    .unwrap_err()
    .contains("auto_checkpoint"));
    for mode in ["worktrees", "all", "off"] {
        assert!(Config {
            auto_checkpoint: Some(mode.into()),
            ..Config::default()
        }
        .validate()
        .is_ok());
    }
}

#[cfg(unix)]
pub(crate) fn wait_for_file(path: &Path) -> String {
    for _ in 0..200 {
        if let Ok(text) = fs::read_to_string(path) {
            if !text.is_empty() {
                return text;
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("{} never appeared", path.display());
}

/// End to end through a daemon: a worktree, a pane started in it, the diff
/// and checkpoints for that pane, restart survival, and guarded removal.
#[cfg(unix)]
#[test]
fn daemon_runs_a_pane_in_a_worktree_and_reviews_its_changes() {
    let test = TestRepo::new();
    // Each pane's shell records where it started and which workspace it was
    // told about, then stays alive.
    let config = Config {
        shell: Some("/bin/sh".to_string()),
        shell_args: Some(vec![
            "-c".to_string(),
            "printf '%s|%s' \"$PWD\" \"$SGIAN_WORKSPACE\" > started.txt; sleep 30".to_string(),
        ]),
        worktree_dir: Some(test.worktrees.to_string_lossy().to_string()),
        ..Config::default()
    };
    let mut daemon = TestDaemon::spawn_with_cwd(config.clone(), test.repo.clone());
    let client = daemon.client();

    let created: Value = client
        .request(DaemonRequest::WorktreeCreate {
            repo: None,
            name: "fix-login".into(),
            branch: None,
            base: None,
            skip_setup: false,
        })
        .expect("create worktree");
    let path = PathBuf::from(created["path"].as_str().unwrap());
    assert!(path.starts_with(&test.worktrees));
    assert_eq!(created["branch"], json!("fix-login"));
    assert_eq!(created["branch_created"], json!(true));

    let pane: Pane = client
        .request(DaemonRequest::CreatePane {
            title: Some("fix".into()),
            profile: None,
            cwd: Some(path.to_string_lossy().to_string()),
        })
        .expect("create pane in worktree");
    let started = wait_for_file(&path.join("started.txt"));
    assert_eq!(
        started,
        format!("{}|{}", path.display(), test.repo.display()),
        "the pane starts in the worktree and knows its workspace"
    );
    let snapshot: Value = client
        .request(DaemonRequest::Snapshot {
            pane_id: pane.id.clone(),
        })
        .expect("snapshot");
    assert_eq!(snapshot["cwd"], json!(path.to_string_lossy()));

    // A pane without a cwd still starts in the workspace, with no variable.
    let plain: Pane = client
        .request(DaemonRequest::CreatePane {
            title: None,
            profile: None,
            cwd: None,
        })
        .expect("create plain pane");
    assert_eq!(
        wait_for_file(&test.repo.join("started.txt")),
        format!("{}|", test.repo.display())
    );
    let missing: Result<Pane, String> = client.request(DaemonRequest::CreatePane {
        title: None,
        profile: None,
        cwd: Some("no/such/dir".into()),
    });
    assert!(missing.unwrap_err().contains("pane cwd"));

    // The pane's work, reviewed by pane id.
    fs::write(path.join("README.md"), "hello\nfixed\n").unwrap();
    let by_pane = GitTarget {
        pane_id: Some(pane.id.clone()),
        ..GitTarget::default()
    };
    let diff: Value = client
        .request(DaemonRequest::GitDiff {
            target: by_pane.clone(),
            scope: DiffScope::Branch,
            base: None,
            path: None,
            stat_only: false,
            from_checkpoint: None,
            to_checkpoint: None,
        })
        .expect("diff by pane");
    assert_eq!(diff["root"], json!(path.to_string_lossy()));
    assert_eq!(diff["base"], json!("main"));
    let mut paths: Vec<&str> = diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["README.md", "started.txt"]);
    assert!(diff["patch"].as_str().unwrap().contains("+fixed"));

    // Checkpoint, change, compare, restore: all addressed by worktree name.
    let by_name = GitTarget {
        worktree: Some("fix-login".into()),
        ..GitTarget::default()
    };
    let first: Value = client
        .request(DaemonRequest::CheckpointCreate {
            target: by_pane.clone(),
            label: Some("before".into()),
        })
        .expect("checkpoint");
    assert_eq!(first["id"], json!(1));
    fs::write(path.join("README.md"), "hello\nbroken\n").unwrap();
    fs::write(path.join("scratch.txt"), "junk\n").unwrap();
    let since: Value = client
        .request(DaemonRequest::GitDiff {
            target: by_name.clone(),
            scope: DiffScope::default(),
            base: None,
            path: None,
            stat_only: true,
            from_checkpoint: Some("1".into()),
            to_checkpoint: None,
        })
        .expect("diff since checkpoint");
    assert_eq!(since["scope"], json!("range"));
    assert_eq!(since["files"].as_array().unwrap().len(), 2);
    assert_eq!(since["patch"], json!(""));
    let dangling: Result<Value, String> = client.request(DaemonRequest::GitDiff {
        target: by_name.clone(),
        scope: DiffScope::default(),
        base: None,
        path: None,
        stat_only: true,
        from_checkpoint: None,
        to_checkpoint: Some("1".into()),
    });
    assert!(dangling.unwrap_err().contains("needs from_checkpoint"));

    let restored: Value = client
        .request(DaemonRequest::CheckpointRestore {
            target: by_name.clone(),
            id: "1".into(),
        })
        .expect("restore");
    assert_eq!(restored["undo"]["id"], json!(2));
    assert_eq!(restored["removed"], json!(["scratch.txt"]));
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "hello\nfixed\n"
    );
    let listed: Value = client
        .request(DaemonRequest::CheckpointList {
            target: by_name.clone(),
        })
        .expect("list checkpoints");
    assert_eq!(listed["checkpoints"].as_array().unwrap().len(), 2);
    assert_eq!(listed["root"], json!(path.to_string_lossy()));

    // The worktree list names the pane working in it.
    let worktrees: Value = client
        .request(DaemonRequest::WorktreeList { repo: None })
        .expect("list worktrees");
    let entries = worktrees["worktrees"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["main"], json!(true));
    assert_eq!(entries[0]["panes"], json!([]));
    assert_eq!(entries[1]["name"], json!("fix-login"));
    assert_eq!(entries[1]["panes"], json!([pane.id]));
    assert_eq!(entries[1]["dirty"], json!(true));

    // The pane's directory survives a daemon restart.
    fs::remove_file(path.join("started.txt")).unwrap();
    daemon.restart(config);
    let client = daemon.client();
    client
        .request::<Value>(DaemonRequest::RestartPaneTerminal {
            pane_id: pane.id.clone(),
        })
        .expect("restart pane");
    assert!(wait_for_file(&path.join("started.txt")).starts_with(&format!("{}|", path.display())));

    // Removal is refused while a pane is in it, then while it is dirty.
    let remove = |force: bool| -> Result<Value, String> {
        client.request(DaemonRequest::WorktreeRemove {
            repo: None,
            name: "fix-login".into(),
            force,
            delete_branch: true,
        })
    };
    let in_use = remove(false).unwrap_err();
    assert!(
        in_use.contains(&format!("in use by {}", pane.id)),
        "{in_use}"
    );
    // Forcing it closes the pane rather than leaving it in a deleted
    // directory.
    let removed = remove(true).expect("forced removal");
    assert_eq!(removed["forced"], json!(true));
    assert_eq!(removed["branch_deleted"], json!(true));
    assert_eq!(removed["closed_panes"], json!([pane.id]));
    assert!(!path.exists());
    let after: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap after removal");
    assert!(after.panes.iter().all(|open| open.id != pane.id));
    assert!(after.panes.iter().any(|open| open.id == plain.id));
    // Its checkpoints went with it.
    assert_eq!(test.git(&["for-each-ref", "refs/sgian"]), "");

    // Every change is in the repository's ledger, in order, and the chain
    // verifies; the closed pane's own ledger says why it went.
    let ledger_kinds = |key: &str| -> Vec<String> {
        let ledger: Value = client
            .request(DaemonRequest::PaneLedger {
                page: None,
                pane_id: key.to_string(),
                limit: 0,
                verify: true,
            })
            .expect("ledger verifies");
        assert_eq!(ledger["ok"], json!(true));
        ledger["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| record["type"].as_str().unwrap().to_string())
            .collect()
    };
    let key = removed["ledger"].as_str().expect("ledger key");
    assert_eq!(created["ledger"], json!(key));
    assert!(key.starts_with("git-"), "{key}");
    assert_eq!(
        ledger_kinds(key),
        [
            "worktree.created",
            "checkpoint.created",
            "checkpoint.restored",
            "worktree.removed",
        ]
    );
    assert!(ledger_kinds(&pane.id).contains(&"worktree.removed".to_string()));

    let _ = plain;
    daemon.shutdown();
}

/// An agent pane started in a worktree is checkpointed before each message
/// sent to it; a pane in the workspace is not, unless `auto_checkpoint` says
/// `all`; `off` stops both.
#[cfg(unix)]
#[test]
fn agent_messages_checkpoint_worktree_panes_automatically() {
    let test = TestRepo::new();
    let fake = install_fake_claude();
    let config = |mode: Option<&str>| Config {
        worktree_dir: Some(test.worktrees.to_string_lossy().to_string()),
        auto_checkpoint: mode.map(str::to_string),
        ..agent_test_config(&fake)
    };
    let mut daemon = TestDaemon::spawn_with_cwd(config(None), test.repo.clone());
    let client = daemon.client();
    let created: Value = client
        .request(DaemonRequest::WorktreeCreate {
            repo: None,
            name: "agent".into(),
            branch: None,
            base: None,
            skip_setup: false,
        })
        .expect("create worktree");
    let path = PathBuf::from(created["path"].as_str().unwrap());

    let mut reader = subscribe_events(&client);
    let in_worktree: Pane = client
        .request(DaemonRequest::CreateAgentPaneWithSpec {
            title: None,
            backend: None,
            model: None,
            cwd: Some(path.to_string_lossy().to_string()),
        })
        .expect("agent pane in worktree");
    read_agent_event(&mut reader, &in_worktree.id, "session");
    let in_workspace: Pane = client
        .request(DaemonRequest::CreateAgentPane { title: None })
        .expect("agent pane in workspace");
    read_agent_event(&mut reader, &in_workspace.id, "session");

    let send = |client: &DaemonClient, pane: &Pane, text: &str| {
        client
            .request::<CommandOk>(DaemonRequest::SendAgentMessage {
                lease: AgentLease::default(),
                message_id: None,
                pane_id: pane.id.clone(),
                text: text.to_string(),
            })
            .expect("send agent message");
    };
    let checkpoints = |client: &DaemonClient, pane: &Pane| -> Vec<String> {
        let listed: Value = client
            .request(DaemonRequest::CheckpointList {
                target: GitTarget {
                    pane_id: Some(pane.id.clone()),
                    ..GitTarget::default()
                },
            })
            .expect("list checkpoints");
        listed["checkpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|checkpoint| checkpoint["label"].as_str().unwrap().to_string())
            .collect()
    };

    fs::write(path.join("notes.txt"), "one\n").unwrap();
    send(
        &client,
        &in_worktree,
        "\n  rename the helper\nand fix its callers",
    );
    read_agent_event(&mut reader, &in_worktree.id, "turn_complete");
    assert_eq!(
        checkpoints(&client, &in_worktree),
        vec![format!("{} before: rename the helper", in_worktree.id)]
    );
    // Nothing changed before the next message: no duplicate.
    send(&client, &in_worktree, "thanks");
    read_agent_event(&mut reader, &in_worktree.id, "turn_complete");
    assert_eq!(checkpoints(&client, &in_worktree).len(), 1);
    fs::write(path.join("notes.txt"), "two\n").unwrap();
    send(&client, &in_worktree, "again");
    read_agent_event(&mut reader, &in_worktree.id, "turn_complete");
    assert_eq!(checkpoints(&client, &in_worktree).len(), 2);

    // The default leaves a pane in the workspace alone.
    test.write("main-notes.txt", "one\n");
    send(&client, &in_workspace, "hello");
    read_agent_event(&mut reader, &in_workspace.id, "turn_complete");
    assert!(checkpoints(&client, &in_workspace).is_empty());
    drop(reader);

    daemon.restart(config(Some("all")));
    let client = daemon.client();
    let mut reader = subscribe_events(&client);
    send(&client, &in_workspace, "hello again");
    read_agent_event(&mut reader, &in_workspace.id, "turn_complete");
    assert_eq!(
        checkpoints(&client, &in_workspace),
        vec![format!("{} before: hello again", in_workspace.id)]
    );
    drop(reader);

    daemon.restart(config(Some("off")));
    let client = daemon.client();
    let mut reader = subscribe_events(&client);
    fs::write(path.join("notes.txt"), "three\n").unwrap();
    send(&client, &in_worktree, "one more");
    read_agent_event(&mut reader, &in_worktree.id, "turn_complete");
    assert_eq!(checkpoints(&client, &in_worktree).len(), 2);
    drop(reader);
    daemon.shutdown();
}

#[test]
fn large_git_patch_is_clipped_in_the_pipe_and_reported() {
    let test = TestRepo::new();
    test.write("README.md", &"λ".repeat(gitdiff::PATCH_MAX_BYTES));
    let result = diff(&test, &test.repo, DiffScope::Uncommitted);
    assert!(result.truncated);
    assert!(result.patch.starts_with("diff --git"));
    assert!(result.patch.len() <= gitdiff::PATCH_MAX_BYTES);
    assert!(!result.patch.contains('�'));
}

#[cfg(unix)]
#[test]
fn git_and_gh_pipe_collection_caps_both_streams_and_preserves_the_requested_end() {
    use crate::git::{output_before, Capture};
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("output");
    fs::write(&fixture, vec![b'x'; 9 * 1024 * 1024]).unwrap();
    let capture = |limit| {
        let mut command = std::process::Command::new("/bin/sh");
        command.current_dir(dir.path()).args([
            "-c",
            "printf begin; cat output; printf end; cat output >&2; printf diagnostic >&2",
        ]);
        output_before(
            &mut command,
            Some(Instant::now() + Duration::from_secs(15)),
            "gh",
            limit,
        )
    };
    let prefix = capture(Capture::Prefix(6)).unwrap();
    assert!(prefix.truncated);
    assert_eq!(prefix.stdout, "beginx");
    assert_eq!(prefix.stderr.len(), 64 * 1024);
    assert!(prefix.stderr.ends_with("diagnostic"));
    let tail = capture(Capture::Tail(5)).unwrap();
    assert!(tail.truncated);
    assert_eq!(tail.stdout, "xxend");
    assert!(capture(Capture::Complete)
        .unwrap_err()
        .contains("output exceeds"));
}

#[cfg(unix)]
#[test]
fn deadline_terminates_inherited_pipes_even_when_the_leader_already_exited() {
    use crate::git::{output_before, Capture};
    // The descendant owns the last write end. Its EOF proves that the
    // deadline stopped it, not just that the collector stopped waiting.
    use std::os::unix::net::UnixStream;
    for leader in ["exit 0", "wait"] {
        let (mut monitor, writer) = UnixStream::pair().unwrap();
        monitor
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut command = std::process::Command::new("/bin/sh");
        let writer: std::os::fd::OwnedFd = writer.into();
        command.stdin(std::process::Stdio::from(writer));
        command.args(["-c", &format!("exec 3<&0; sleep 5 <&3 & {leader}")]);
        let start = Instant::now();
        let result = output_before(
            &mut command,
            Some(start + Duration::from_millis(200)),
            "gh",
            Capture::Complete,
        );
        drop(command);
        assert_eq!(result.unwrap_err(), "gh did not finish in time");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(monitor.read(&mut [0]).unwrap(), 0);
    }
}

#[cfg(unix)]
#[test]
fn git_calls_with_a_deadline_are_killed_when_they_overrun() {
    let test = TestRepo::new();
    let started = Instant::now();
    let slow = Git::at(&test.repo)
        .deadline(Some(Instant::now() + Duration::from_millis(150)))
        .output(["-c", "alias.wait=!sleep 3", "wait"]);
    assert_eq!(slow.unwrap_err(), crate::git::GIT_TIMED_OUT);
    assert!(started.elapsed() < Duration::from_secs(2));
    // Inside its deadline a call behaves as it does without one.
    let quick = Git::at(&test.repo)
        .deadline(Some(Instant::now() + Duration::from_secs(30)))
        .run(["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(quick.as_deref(), Ok("main"));
    // A capture that cannot read the tree in time records nothing.
    fs::write(test.repo.join("new.txt"), "x\n").unwrap();
    let late = checkpoint::create_within(&test.repo, "late", Some(Duration::ZERO));
    assert!(late.unwrap_err().ends_with(crate::git::GIT_TIMED_OUT));
    assert!(checkpoint::list(&test.repo).unwrap().is_empty());
    assert_eq!(test.git(&["status", "--porcelain"]), "?? new.txt");
}

/// An agent running in an ordinary shell pane reports `UserPromptSubmit`
/// through its hook; a pane in a worktree is checkpointed at that moment, a
/// pane in the workspace is not.
#[cfg(unix)]
#[test]
fn prompt_submit_hooks_checkpoint_shell_panes_in_worktrees() {
    let test = TestRepo::new();
    let daemon = TestDaemon::spawn_with_cwd(
        Config {
            shell: Some("/bin/sh".to_string()),
            agent_probe_interval_ms: Some(0),
            worktree_dir: Some(test.worktrees.to_string_lossy().to_string()),
            ..Config::default()
        },
        test.repo.clone(),
    );
    let client = daemon.client();
    let created: Value = client
        .request(DaemonRequest::WorktreeCreate {
            repo: None,
            name: "tui".into(),
            branch: None,
            base: None,
            skip_setup: false,
        })
        .expect("create worktree");
    let path = PathBuf::from(created["path"].as_str().unwrap());
    let in_worktree: Pane = client
        .request(DaemonRequest::CreatePane {
            title: None,
            profile: None,
            cwd: Some(path.to_string_lossy().to_string()),
        })
        .expect("pane in worktree");
    let in_workspace: Pane = client
        .request(DaemonRequest::CreatePane {
            title: None,
            profile: None,
            cwd: None,
        })
        .expect("pane in workspace");

    let shell_pid = |pane_id: &str| -> u32 {
        client
            .request::<CommandOk>(DaemonRequest::EnsurePaneTerminal {
                pane_id: pane_id.to_string(),
            })
            .expect("ensure terminal");
        client
            .request::<CommandOk>(DaemonRequest::SendInput {
                pane_id: pane_id.to_string(),
                input: "echo SHELLPID=$$\n".to_string(),
            })
            .expect("print pid");
        for _ in 0..200 {
            let found: Value = client
                .request(DaemonRequest::SearchScrollback {
                    pane_id: pane_id.to_string(),
                    needle: "SHELLPID=".to_string(),
                    ignore_case: false,
                    limit: 0,
                })
                .expect("search");
            let pid = found["matches"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|hit| hit["text"].as_str())
                .filter_map(|text| text.strip_prefix("SHELLPID="))
                .filter_map(|rest| rest.trim().parse::<u32>().ok())
                .next();
            if let Some(pid) = pid {
                return pid;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("pane {pane_id} never printed its shell pid");
    };
    let signal = |pid: u32, event: &str| -> Value {
        client
            .request(DaemonRequest::AgentSignal {
                pid,
                event: event.to_string(),
                notification_type: None,
                message: None,
                session_id: Some("s1".to_string()),
                error: None,
                background_tasks: None,
            })
            .expect("signal")
    };
    let labels = |dir: &Path| -> Vec<String> {
        checkpoint::list(dir)
            .unwrap()
            .into_iter()
            .map(|checkpoint| checkpoint.label)
            .collect()
    };

    let worktree_pid = shell_pid(&in_worktree.id);
    fs::write(path.join("notes.txt"), "one\n").unwrap();
    // Only the start of a turn captures.
    assert_eq!(signal(worktree_pid, "PreToolUse")["mapped"], json!(true));
    assert!(labels(&path).is_empty());
    let mapped = signal(worktree_pid, "UserPromptSubmit");
    assert_eq!(mapped["pane_id"], json!(in_worktree.id));
    assert_eq!(labels(&path), [format!("{} before prompt", in_worktree.id)]);
    // Nothing changed since: no second checkpoint.
    signal(worktree_pid, "UserPromptSubmit");
    assert_eq!(labels(&path).len(), 1);
    fs::write(path.join("notes.txt"), "two\n").unwrap();
    signal(worktree_pid, "UserPromptSubmit");
    assert_eq!(labels(&path).len(), 2);

    // The pane's ledger carries each capture and what triggered it.
    let ledger: Value = client
        .request(DaemonRequest::PaneLedger {
            page: None,
            pane_id: in_worktree.id.clone(),
            limit: 0,
            verify: false,
        })
        .expect("pane ledger");
    let captures: Vec<&Value> = ledger["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|record| record["type"] == json!("checkpoint.created"))
        .collect();
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[0]["payload"]["trigger"], json!("hook"));
    assert_eq!(captures[0]["payload"]["id"], json!(1));

    // A pane in the workspace itself is left alone under the default mode.
    let workspace_pid = shell_pid(&in_workspace.id);
    fs::write(test.repo.join("scratch.txt"), "x\n").unwrap();
    assert_eq!(
        signal(workspace_pid, "UserPromptSubmit")["pane_id"],
        json!(in_workspace.id)
    );
    assert!(labels(&test.repo).is_empty());
    daemon.shutdown();
}

/// A forced removal that cannot succeed is refused before any pane closes.
#[test]
fn forced_worktree_removal_never_loses_panes_to_a_refusal() {
    let test = TestRepo::new();
    let daemon = TestDaemon::spawn_with_cwd(
        Config {
            worktree_dir: Some(test.worktrees.to_string_lossy().to_string()),
            ..Config::default()
        },
        test.repo.clone(),
    );
    let client = daemon.client();
    let initial: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    let created: Value = client
        .request(DaemonRequest::WorktreeCreate {
            repo: None,
            name: "only".into(),
            branch: None,
            base: None,
            skip_setup: false,
        })
        .expect("create worktree");
    let path = created["path"].as_str().unwrap().to_string();
    for _ in 0..2 {
        client
            .request::<Pane>(DaemonRequest::CreatePane {
                title: None,
                profile: None,
                cwd: Some(path.clone()),
            })
            .expect("pane in worktree");
    }
    let remove = || -> Result<Value, String> {
        client.request(DaemonRequest::WorktreeRemove {
            repo: None,
            name: "only".into(),
            force: true,
            delete_branch: false,
        })
    };
    let open = || -> usize {
        client
            .request::<WorkspaceSnapshot>(DaemonRequest::BootstrapWorkspace)
            .expect("bootstrap")
            .panes
            .len()
    };

    test.git(&["worktree", "lock", &path]);
    assert!(remove().unwrap_err().contains("locked"));
    assert_eq!(open(), initial.panes.len() + 2);
    test.git(&["worktree", "unlock", &path]);

    for pane in &initial.panes {
        client
            .request::<Value>(DaemonRequest::ClosePane {
                pane_id: pane.id.clone(),
            })
            .expect("close initial pane");
    }
    assert!(remove().unwrap_err().contains("every open pane"));
    assert_eq!(open(), 2);
    assert!(Path::new(&path).exists());

    client
        .request::<Pane>(DaemonRequest::CreatePane {
            title: None,
            profile: None,
            cwd: None,
        })
        .expect("pane elsewhere");
    assert_eq!(
        remove().expect("removal")["closed_panes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(open(), 1);
    assert!(!Path::new(&path).exists());
    daemon.shutdown();
}
