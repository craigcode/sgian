//! Shared context notes (docs/design/shared-context-notes.md, step 1): the
//! pure pieces (names, front matter, dates) and the daemon path end to end
//! (write, list with scrub, ledger, dossier, remove, credentials, caps).

use super::*;
use crate::notes::*;

#[test]
fn note_names_front_matter_and_dates_are_pure() {
    assert_eq!(civil_date(0), "1970-01-01");
    // 1e9 seconds: 2001-09-09T01:46:40Z.
    assert_eq!(civil_date(1_000_000_000_000), "2001-09-09");
    // 2024-02-29T12:00:00Z (a leap day).
    assert_eq!(civil_date(1_709_208_000_000), "2024-02-29");

    assert_eq!(note_slug("Flaky auth test!"), "flaky-auth-test");
    assert_eq!(
        note_slug("  Decided: PG over SQLite  "),
        "decided-pg-over-sqlite"
    );
    assert_eq!(note_slug("***"), "note");
    assert!(note_slug(&"word ".repeat(40)).len() <= 48);

    let mut taken = HashSet::new();
    assert_eq!(
        note_file_name(1_000_000_000_000, "Flaky auth test", &taken),
        "2001-09-09-flaky-auth-test.md"
    );
    taken.insert("2001-09-09-flaky-auth-test.md".to_string());
    assert_eq!(
        note_file_name(1_000_000_000_000, "Flaky auth test", &taken),
        "2001-09-09-flaky-auth-test-2.md"
    );

    let meta = NoteMeta {
        title: "Flaky auth test".into(),
        holder: "craig@mac".into(),
        pane: Some("pane-3".into()),
        written_at_ms: 1_000_000_000_000,
    };
    let text = render_note(&meta, "The auth test flakes when the clock skews.");
    assert!(text.starts_with("---\ntitle: Flaky auth test\nholder: craig@mac\npane: pane-3\n"));
    let (parsed, body) = parse_note(&text);
    assert_eq!(parsed, Some(meta));
    assert_eq!(body, "The auth test flakes when the clock skews.\n");

    // Not the daemon's front matter: the whole text is the body.
    assert_eq!(parse_note("just text"), (None, "just text"));
    assert_eq!(
        parse_note("---\ntitle: only\n---\n\nbody").0,
        None,
        "a block without holder and timestamp is not ours"
    );

    assert_eq!(
        note_change_from_path(Path::new(
            "/repo/.sgian/projects/feature/notes/2026-10-09-flaky.md"
        )),
        Some(("feature".to_string(), "2026-10-09-flaky.md".to_string()))
    );
    assert_eq!(
        note_change_from_path(Path::new("/repo/.sgian/projects/feature/README.md")),
        None
    );
    assert_eq!(
        note_change_from_path(Path::new("/repo/.sgian/projects/feature/notes/.swp.md")),
        None
    );
    assert_eq!(
        note_change_from_path(Path::new("/repo/.sgian/projects/feature/notes")),
        None
    );

    assert!(validate_note_file("2026-10-09-flaky.md").is_ok());
    assert!(validate_note_file("../escape.md").is_err());
    assert!(validate_note_file(".hidden.md").is_err());
    assert!(validate_note_file("notes.txt").is_err());
    assert!(validate_note_file(".md").is_err());
}

#[test]
fn project_note_args_parse() {
    let args = |s: &str| -> Vec<String> { s.split(' ').map(str::to_string).collect() };
    let parsed = parse_project_args(&args("notes feature")).expect("notes");
    assert_eq!(parsed.verb, ProjectVerb::Notes);
    assert_eq!(parsed.name.as_deref(), Some("feature"));

    let parsed = parse_project_args(&args(
        "note add feature --title Flaky --body text --pane 2 --as kranz-run-1",
    ))
    .expect("note add");
    assert_eq!(parsed.verb, ProjectVerb::NoteAdd);
    assert_eq!(parsed.name.as_deref(), Some("feature"));
    assert_eq!(parsed.title.as_deref(), Some("Flaky"));
    assert_eq!(parsed.body.as_deref(), Some("text"));
    assert_eq!(parsed.pane.as_deref(), Some("2"));
    assert_eq!(parsed.holder.as_deref(), Some("kranz-run-1"));

    let parsed = parse_project_args(&args("note rm feature 2026-10-09-flaky.md")).expect("rm");
    assert_eq!(parsed.verb, ProjectVerb::NoteRm);
    assert_eq!(parsed.note_file.as_deref(), Some("2026-10-09-flaky.md"));

    assert!(
        parse_project_args(&args("note add feature")).is_err(),
        "title required"
    );
    assert!(
        parse_project_args(&args("note add feature --title T --body b --file f")).is_err(),
        "body and file are alternatives"
    );
    assert!(parse_project_args(&args("note rm feature")).is_err());
    assert!(parse_project_args(&args("note burn feature")).is_err());
    assert!(
        parse_project_args(&args("show feature --title T")).is_err(),
        "note flags are refused elsewhere"
    );
    assert!(
        parse_project_args(&args("ledger feature --as me")).is_err(),
        "--as is a note flag"
    );
    assert_eq!(
        request_scope(&DaemonRequest::ProjectNotes { name: "f".into() }),
        ClientScope::Read
    );
    assert_eq!(
        request_scope(&DaemonRequest::ProjectNoteAdd {
            name: "f".into(),
            title: "t".into(),
            body: "b".into(),
            holder: "h".into(),
            pane_id: None
        }),
        ClientScope::Write
    );
    assert_eq!(
        request_scope(&DaemonRequest::ProjectUpdate {
            name: "f".into(),
            goal: None,
            repo: None,
            notify_notes: Some(true),
        }),
        ClientScope::Write
    );

    let set_on = parse_project_args(&args("set feature --notify-notes")).expect("set on");
    assert_eq!(set_on.verb, ProjectVerb::Set);
    assert_eq!(set_on.name.as_deref(), Some("feature"));
    assert_eq!(set_on.notify_notes, Some(true));

    let set_off =
        parse_project_args(&args("update feature --no-notify-notes --goal done")).expect("set off");
    assert_eq!(set_off.verb, ProjectVerb::Set);
    assert_eq!(set_off.notify_notes, Some(false));
    assert_eq!(set_off.goal.as_deref(), Some("done"));

    let new_on = parse_project_args(&args("new feature --notify-notes")).expect("new on");
    assert_eq!(new_on.verb, ProjectVerb::New);
    assert_eq!(new_on.notify_notes, Some(true));

    assert!(
        parse_project_args(&args("set feature --notify-notes --no-notify-notes")).is_err(),
        "conflicting flags rejected"
    );
    assert!(
        parse_project_args(&args("set feature")).is_err(),
        "project set requires at least one mutation flag"
    );
    assert!(
        parse_project_args(&args("show feature --notify-notes")).is_err(),
        "--notify-notes refused outside new/set"
    );
}

#[test]
fn project_notes_are_written_listed_scrubbed_and_ledgered() {
    let repo = tempfile::tempdir().expect("tempdir");
    fs::create_dir(repo.path().join(".git")).expect("mark the repo");
    let daemon = TestDaemon::spawn(Config::default());
    let client = daemon.client();
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "feature".into(),
            goal: Some("ship it".into()),
            repo: Some(repo.path().display().to_string()),
            notify_notes: false,
        })
        .expect("create project");

    // A note through the daemon: attributed, hashed, ledgered.
    let added: Value = client
        .request(DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Flaky auth test".into(),
            body: "The auth test flakes when\u{200B}the clock skews.".into(),
            holder: "craig@mac".into(),
            pane_id: Some("pane-1".into()),
        })
        .expect("add note");
    let file = added["file"].as_str().expect("file").to_string();
    assert!(file.ends_with("-flaky-auth-test.md"), "{file}");
    let notes_dir = repo
        .path()
        .join(".sgian")
        .join("projects")
        .join("feature")
        .join("notes");
    assert!(notes_dir.join(&file).is_file());
    let stored = fs::read_to_string(notes_dir.join(&file)).expect("read note");
    assert!(stored.contains("holder: craig@mac\npane: pane-1\n"));
    assert!(
        stored.contains('\u{200B}'),
        "the file keeps what was written; the scrub is on read"
    );

    // A file written outside the daemon: listed with evidence `file`.
    fs::write(
        notes_dir.join("2020-01-01-raw.md"),
        "\u{1b}[31mred\u{1b}[0m text\n",
    )
    .expect("write raw note");

    let listing: Value = client
        .request(DaemonRequest::ProjectNotes {
            name: "feature".into(),
        })
        .expect("list notes");
    assert_eq!(listing["format"], json!(NOTES_FORMAT));
    assert_eq!(listing["total"], json!(2));
    let notes = listing["notes"].as_array().expect("notes");
    assert_eq!(notes[0]["file"], json!(file));
    assert_eq!(notes[0]["evidence"], json!("daemon"));
    assert_eq!(notes[0]["holder"], json!("craig@mac"));
    assert_eq!(notes[0]["pane"], json!("pane-1"));
    assert_eq!(notes[0]["title"], json!("Flaky auth test"));
    assert_eq!(
        notes[0]["body"],
        json!("The auth test flakes whenthe clock skews."),
        "the zero-width space is removed from what a person reads"
    );
    assert_eq!(notes[0]["tricks"]["invisible"], json!(1));
    assert_eq!(notes[0]["hash"], added["hash"]);
    assert_eq!(notes[1]["file"], json!("2020-01-01-raw.md"));
    assert_eq!(notes[1]["evidence"], json!("file"));
    assert!(notes[1]["holder"].is_null());
    assert_eq!(notes[1]["title"], json!("2020-01-01-raw"));
    assert_eq!(
        notes[1]["body"],
        json!("red text"),
        "colour codes are dropped silently and are not tricks"
    );
    assert!(notes[1]["tricks"].is_null());
    assert_eq!(listing["tricks"]["invisible"], json!(1));

    // The project's own ledger carries the write; the merged ledger and the
    // dossier include it.
    let ledger: Value = client
        .request(DaemonRequest::ProjectLedger {
            page: None,
            name: "feature".into(),
            limit: 0,
        })
        .expect("project ledger");
    let records = ledger["records"].as_array().expect("records");
    let note_added = records
        .iter()
        .find(|record| record["type"] == json!("note.added"))
        .expect("note.added record");
    assert_eq!(note_added["pane_id"], json!("project-feature"));
    assert_eq!(note_added["payload"]["file"], json!(file));
    assert_eq!(note_added["payload"]["holder"], json!("craig@mac"));
    assert_eq!(note_added["payload"]["hash"], added["hash"]);
    let dossier: Value = client
        .request(DaemonRequest::ProjectDossier {
            name: "feature".into(),
            lines: 0,
        })
        .expect("dossier");
    assert_eq!(dossier["notes"]["total"], json!(2));
    assert_eq!(dossier["ledger"]["chain"]["verified"], json!(true));
    assert_eq!(dossier["ledger"]["chain"]["records"], json!(1));

    // Caps and shape.
    let too_long: Result<Value, String> = client.request(DaemonRequest::ProjectNoteAdd {
        name: "feature".into(),
        title: "big".into(),
        body: "a".repeat(NOTE_MAX_BYTES + 1),
        holder: "craig@mac".into(),
        pane_id: None,
    });
    assert!(too_long.unwrap_err().contains("longer than"));
    let two_lines: Result<Value, String> = client.request(DaemonRequest::ProjectNoteAdd {
        name: "feature".into(),
        title: "one\ntwo".into(),
        body: "b".into(),
        holder: "craig@mac".into(),
        pane_id: None,
    });
    assert!(two_lines.unwrap_err().contains("one line"));
    let escape: Result<Value, String> = client.request(DaemonRequest::ProjectNoteRemove {
        name: "feature".into(),
        file: "../../escape.md".into(),
        holder: "craig@mac".into(),
    });
    assert!(escape.unwrap_err().contains("may only contain"));
    let unknown: Result<Value, String> = client.request(DaemonRequest::ProjectNotes {
        name: "nope".into(),
    });
    assert!(unknown.unwrap_err().contains("unknown project"));

    // Remove: ledgered with the hash of what went.
    let removed: Value = client
        .request(DaemonRequest::ProjectNoteRemove {
            name: "feature".into(),
            file: file.clone(),
            holder: "craig@mac".into(),
        })
        .expect("remove note");
    assert_eq!(removed["hash"], added["hash"]);
    assert!(!notes_dir.join(&file).exists());
    let again: Result<Value, String> = client.request(DaemonRequest::ProjectNoteRemove {
        name: "feature".into(),
        file: file.clone(),
        holder: "craig@mac".into(),
    });
    assert!(again.unwrap_err().contains("no note"));
    let ledger: Value = client
        .request(DaemonRequest::ProjectLedger {
            page: None,
            name: "feature".into(),
            limit: 0,
        })
        .expect("project ledger");
    let kinds: Vec<&str> = ledger["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["pane_id"] == json!("project-feature"))
        .filter_map(|record| record["type"].as_str())
        .collect();
    assert_eq!(kinds, vec!["note.added", "note.removed"]);

    // The ctl document is bounded and marks the guarded note.
    let listing: Value = client
        .request(DaemonRequest::ProjectNotes {
            name: "feature".into(),
        })
        .expect("list notes");
    let mut out = Vec::new();
    write_notes_document(&mut out, &listing).expect("document");
    let text = String::from_utf8(out).expect("utf8");
    assert!(text.starts_with("feature\t1 note(s)\t"), "{text}");
    assert!(text.contains("## 2020-01-01-raw.md\tfile\t-\n2020-01-01-raw\n\nred text\n"));

    daemon.shutdown();
}

/// Credentials bind the writer: a viewer lists but cannot write, a writer
/// writes as itself and nobody else. Unix only, like the other credential
/// tests: the helper hello-s over the Unix socket.
#[cfg(unix)]
#[test]
fn project_notes_honour_client_credentials() {
    let repo = tempfile::tempdir().expect("tempdir");
    fs::create_dir(repo.path().join(".git")).expect("mark the repo");
    let daemon = TestDaemon::spawn(Config::default());
    let client = daemon.client();
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "feature".into(),
            goal: None,
            repo: Some(repo.path().display().to_string()),
            notify_notes: false,
        })
        .expect("create project");

    let viewer: Value = client
        .request(DaemonRequest::IdentityIssue {
            holder: "phone".into(),
            scopes: vec![],
            ttl_secs: None,
        })
        .expect("issue viewer");
    let mut viewer_conn =
        connect_with_client_token(&daemon, viewer["token"].as_str().expect("token"))
            .expect("viewer hello");
    let seen = viewer_conn
        .request(&DaemonRequest::ProjectNotes {
            name: "feature".into(),
        })
        .expect("viewer lists");
    assert!(seen.ok, "{seen:?}");
    let refused = viewer_conn
        .request(&DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "t".into(),
            body: "b".into(),
            holder: "phone".into(),
            pane_id: None,
        })
        .expect("refusal is a response");
    assert!(refused
        .error
        .as_deref()
        .unwrap_or("")
        .contains("read-only credential"));
    let writer: Value = client
        .request(DaemonRequest::IdentityIssue {
            holder: "kranz-run-7".into(),
            scopes: vec!["write".into()],
            ttl_secs: None,
        })
        .expect("issue writer");
    let mut writer_conn =
        connect_with_client_token(&daemon, writer["token"].as_str().expect("token"))
            .expect("writer hello");
    let mismatch = writer_conn
        .request(&DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "t".into(),
            body: "b".into(),
            holder: "craig@mac".into(),
            pane_id: None,
        })
        .expect("refusal is a response");
    assert!(
        mismatch
            .error
            .as_deref()
            .unwrap_or("")
            .contains("does not match"),
        "{mismatch:?}"
    );
    let as_self = writer_conn
        .request(&DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Decided PG over SQLite".into(),
            body: "Postgres: the migration tooling is already there.".into(),
            holder: "kranz-run-7".into(),
            pane_id: None,
        })
        .expect("writer adds");
    assert!(as_self.ok, "{as_self:?}");
    assert_eq!(as_self.result["holder"], json!("kranz-run-7"));

    let listing: Value = client
        .request(DaemonRequest::ProjectNotes {
            name: "feature".into(),
        })
        .expect("list notes");
    assert_eq!(listing["total"], json!(1));
    assert_eq!(listing["notes"][0]["holder"], json!("kranz-run-7"));
    let mut out = Vec::new();
    write_notes_document(&mut out, &listing).expect("document");
    assert!(String::from_utf8(out)
        .expect("utf8")
        .contains("\tkranz-run-7\t"));

    daemon.shutdown();
}

/// The notes root is confined: a relative `repo` is taken from the
/// workspace, a `repo` that is neither the workspace nor a git repository is
/// refused, and the per-project count and byte caps hold.
#[test]
fn project_notes_root_is_confined_and_capped() {
    let workspace = tempfile::tempdir().expect("tempdir");
    let daemon = TestDaemon::spawn_with_cwd(Config::default(), workspace.path().to_path_buf());
    let client = daemon.client();
    let note = |name: &str, title: &str, body: &str| DaemonRequest::ProjectNoteAdd {
        name: name.into(),
        title: title.into(),
        body: body.into(),
        holder: "craig@mac".into(),
        pane_id: None,
    };

    // No repo: notes live under the workspace.
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "here".into(),
            goal: None,
            repo: None,
            notify_notes: false,
        })
        .expect("create");
    let added: Value = client.request(note("here", "Local", "body")).expect("add");
    assert!(added["path"]
        .as_str()
        .expect("path")
        .starts_with(&workspace.path().join(".sgian").display().to_string()));

    // A relative repo resolves from the workspace, not the process cwd.
    fs::create_dir_all(workspace.path().join("sub").join(".git")).expect("sub repo");
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "rel".into(),
            goal: None,
            repo: Some("sub".into()),
            notify_notes: false,
        })
        .expect("create");
    let added: Value = client
        .request(note("rel", "Relative", "body"))
        .expect("add");
    assert!(workspace
        .path()
        .join("sub/.sgian/projects/rel/notes")
        .join(added["file"].as_str().expect("file"))
        .is_file());

    // A directory that is not a git repository is refused; nothing is created.
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "loose".into(),
            goal: None,
            repo: Some(elsewhere.path().display().to_string()),
            notify_notes: false,
        })
        .expect("create");
    let refused: Result<Value, String> = client.request(note("loose", "Nope", "body"));
    assert!(refused.unwrap_err().contains("not a git repository"));
    assert!(!elsewhere.path().join(".sgian").exists());
    let listing: Result<Value, String> = client.request(DaemonRequest::ProjectNotes {
        name: "loose".into(),
    });
    assert!(listing.is_err(), "listing uses the same root rule");
    let missing: Result<Value, String> = client.request(note("here", "x", "y"));
    assert!(missing.is_ok());
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "gone".into(),
            goal: None,
            repo: Some(workspace.path().join("absent").display().to_string()),
            notify_notes: false,
        })
        .expect("create");
    let refused: Result<Value, String> = client.request(note("gone", "Nope", "body"));
    assert!(refused.is_err(), "a missing repo is refused, not created");
    assert!(!workspace.path().join("absent").exists());
    // The dossier still comes back, with the notes error inside it.
    let dossier: Value = client
        .request(DaemonRequest::ProjectDossier {
            name: "gone".into(),
            lines: 0,
        })
        .expect("dossier survives an unusable notes root");
    assert!(dossier["notes"]["error"].is_string());

    // Caps: the count, then the bytes.
    let dir = workspace.path().join(".sgian/projects/here/notes");
    for i in 0..(NOTES_MAX_COUNT - 2) {
        fs::write(dir.join(format!("2000-01-01-filler-{i}.md")), "x\n").expect("filler");
    }
    let refused: Result<Value, String> = client.request(note("here", "Full", "body"));
    assert!(refused.unwrap_err().contains("notes already"));
    for i in 0..(NOTES_MAX_COUNT - 2) {
        fs::remove_file(dir.join(format!("2000-01-01-filler-{i}.md"))).expect("rm filler");
    }
    fs::write(
        dir.join("2000-01-01-big.md"),
        "y".repeat(NOTES_DIR_MAX_BYTES - 100),
    )
    .expect("big");
    let refused: Result<Value, String> = client.request(note("here", "Over", &"z".repeat(200)));
    assert!(refused.unwrap_err().contains("would exceed"));
    fs::remove_file(dir.join("2000-01-01-big.md")).expect("rm big");

    // M-02: Symlinked note files are ignored on list, rejected on remove without
    // unlinking the target, and symlinked notes directories are refused.
    #[cfg(unix)]
    {
        let secret_target = workspace.path().join("secret.txt");
        fs::write(&secret_target, "top secret").expect("write secret");
        let symlink_note = dir.join("2099-10-18-evil.md");
        std::os::unix::fs::symlink(&secret_target, &symlink_note).expect("symlink");
        let listing: Value = client
            .request(DaemonRequest::ProjectNotes {
                name: "here".into(),
            })
            .expect("list ignores symlinked note file");
        assert!(
            !listing["notes"]
                .as_array()
                .expect("notes array")
                .iter()
                .any(|n| n["file"] == "2099-10-18-evil.md" || n["body"] == "top secret"),
            "symlinked note file must not be read"
        );
        let refused_rm: Result<Value, String> = client.request(DaemonRequest::ProjectNoteRemove {
            name: "here".into(),
            file: "2099-10-18-evil.md".into(),
            holder: "craig@mac".into(),
        });
        assert!(refused_rm.unwrap_err().contains("not a regular file"));
        assert!(secret_target.exists(), "target file must not be unlinked");
        fs::remove_file(&symlink_note).expect("cleanup symlink");

        let backup_dir = workspace.path().join("notes-backup");
        fs::rename(&dir, &backup_dir).expect("move notes dir aside");
        std::os::unix::fs::symlink(&backup_dir, &dir).expect("symlink notes dir");
        let refused_dir_list: Result<Value, String> = client.request(DaemonRequest::ProjectNotes {
            name: "here".into(),
        });
        assert!(refused_dir_list
            .unwrap_err()
            .contains("refusing to follow symlink"));
        let refused_dir_add: Result<Value, String> =
            client.request(note("here", "AfterSymlink", "x"));
        assert!(refused_dir_add
            .unwrap_err()
            .contains("refusing to follow symlink"));
        fs::remove_file(&dir).expect("remove notes dir symlink");
        fs::rename(&backup_dir, &dir).expect("restore notes dir");
    }

    daemon.shutdown();
}

/// Writes announce: the daemon's own at once with the hash, outside edits
/// through the file watch, removals with no hash, and nothing twice.
#[cfg(unix)]
#[test]
fn project_notes_changes_are_announced_once() {
    let repo = tempfile::tempdir().expect("tempdir");
    fs::create_dir(repo.path().join(".git")).expect("mark the repo");
    let daemon = TestDaemon::spawn(Config::default());
    let client = daemon.client();
    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "feature".into(),
            goal: None,
            repo: Some(repo.path().display().to_string()),
            notify_notes: false,
        })
        .expect("create project");
    let mut events = subscribe_events(&client);
    let next_change = |events: &mut DaemonConnection| {
        read_event_until(events, |event| match event {
            DaemonEvent::ProjectNotesChanged {
                project,
                file,
                hash,
            } => Some((project.clone(), file.clone(), hash.clone())),
            _ => None,
        })
    };

    let added: Value = client
        .request(DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Announced".into(),
            body: "body".into(),
            holder: "craig@mac".into(),
            pane_id: None,
        })
        .expect("add note");
    let file = added["file"].as_str().expect("file").to_string();
    let (project, changed, hash) = next_change(&mut events);
    assert_eq!(
        (project.as_str(), changed.as_str()),
        ("feature", file.as_str())
    );
    assert_eq!(hash.as_deref(), added["hash"].as_str());

    // An edit outside the daemon reaches subscribers through the watch.
    let notes_dir = repo.path().join(".sgian/projects/feature/notes");
    let raw = "written by an editor\n";
    let outside_stage = notes_dir.join(".outside-stage.tmp");
    fs::write(&outside_stage, raw).expect("stage outside write");
    fs::rename(&outside_stage, notes_dir.join("2020-01-01-outside.md")).expect("outside write");
    let (project, changed, hash) = next_change(&mut events);
    assert_eq!(
        (project.as_str(), changed.as_str()),
        ("feature", "2020-01-01-outside.md")
    );
    assert_eq!(hash.as_deref(), Some(note_hash(raw.as_bytes()).as_str()));

    // Removal through the daemon: announced once, with no hash.
    let _: Value = client
        .request(DaemonRequest::ProjectNoteRemove {
            name: "feature".into(),
            file: file.clone(),
            holder: "craig@mac".into(),
        })
        .expect("remove");
    let (_, changed, hash) = next_change(&mut events);
    assert_eq!(changed, file);
    assert_eq!(hash, None);

    // Removal outside the daemon: announced through the watch.
    fs::remove_file(notes_dir.join("2020-01-01-outside.md")).expect("outside remove");
    let (_, changed, hash) = next_change(&mut events);
    assert_eq!(changed, "2020-01-01-outside.md");
    assert_eq!(hash, None);

    // Nothing was announced twice: a probe write is the very next event.
    let probe_stage = notes_dir.join(".probe-stage.tmp");
    fs::write(&probe_stage, "probe\n").expect("stage probe write");
    fs::rename(&probe_stage, notes_dir.join("2020-01-02-probe.md")).expect("probe write");
    let (_, changed, _) = next_change(&mut events);
    assert_eq!(changed, "2020-01-02-probe.md");

    daemon.shutdown();
}

/// Step 4 (docs/design/shared-context-notes.md §"Who reads"): the opt-in
/// prompt line is off by default, enabled per project, carries ONLY the file
/// name (never note contents), skips the authoring pane and panes whose
/// keyboard lease is held, covers external file-watch edits, and is ledgered
/// on each notified pane as a write by `sgian`.
#[cfg(unix)]
#[test]
fn project_note_prompt_line_is_opt_in_skips_origin_and_leased_and_ledgers() {
    let repo = tempfile::tempdir().expect("tempdir");
    fs::create_dir(repo.path().join(".git")).expect("mark the repo");
    // Spawn shells sitting in `cat` so every delivered prompt line echoes
    // cleanly into scrollback without shell-command errors.
    let config = Config {
        shell: Some("/bin/cat".into()),
        shell_args: Some(vec![]),
        ..Config::default()
    };
    let daemon = TestDaemon::spawn(config);
    let client = daemon.client();
    let initial: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    let pane_author = initial.panes[0].id.clone();
    let pane_peer: Pane = client
        .request(DaemonRequest::CreatePane {
            cwd: None,
            title: Some("peer".into()),
            profile: None,
        })
        .expect("peer pane");
    let pane_leased: Pane = client
        .request(DaemonRequest::CreatePane {
            cwd: None,
            title: Some("leased".into()),
            profile: None,
        })
        .expect("leased pane");

    let created: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "feature".into(),
            goal: Some("step 4".into()),
            repo: Some(repo.path().display().to_string()),
            notify_notes: false,
        })
        .expect("create project");
    assert!(!created.notify_notes, "off by default");

    for id in [&pane_author, &pane_peer.id, &pane_leased.id] {
        let _: Value = client
            .request(DaemonRequest::ProjectAssign {
                name: "feature".into(),
                pane_id: id.clone(),
            })
            .expect("assign");
    }
    let _: LeaseInfo = client
        .request(DaemonRequest::TakeLease {
            pane_id: pane_leased.id.clone(),
            holder: "alice".into(),
            force: false,
            why: None,
        })
        .expect("lease third pane");

    // 1. Default off: adding a note sends NOTHING to any pane.
    let secret_body = "NEVER_INJECT_THIS_BODY_SECRET_TOKEN";
    let first: Value = client
        .request(DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Quiet note".into(),
            body: secret_body.into(),
            holder: "craig@mac".into(),
            pane_id: Some(pane_author.clone()),
        })
        .expect("add quiet note");
    thread::sleep(Duration::from_millis(80));
    let peer_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_peer.id.clone(),
        })
        .expect("peer scrollback");
    assert_eq!(
        peer_scroll["scrollback"].as_str().unwrap_or(""),
        "",
        "default-off project must never send unasked prompt lines"
    );
    let first_file = first["file"].as_str().expect("first file");
    assert!(!first_file.is_empty());

    // 2. Enable per project via ProjectUpdate (`ctl project set --notify-notes`).
    let updated: Project = client
        .request(DaemonRequest::ProjectUpdate {
            name: "feature".into(),
            goal: None,
            repo: None,
            notify_notes: Some(true),
        })
        .expect("enable notify_notes");
    assert!(updated.notify_notes);
    assert_eq!(updated.goal.as_deref(), Some("step 4"));

    // 3. Add a note attributed to `pane_author`:
    //    - `pane_peer` receives `[sgian] project notes changed: <file>` (never body!)
    //    - `pane_author` (origin) is skipped
    //    - `pane_leased` (held by alice) is skipped
    let second: Value = client
        .request(DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Loud note".into(),
            body: secret_body.into(),
            holder: "craig@mac".into(),
            pane_id: Some(pane_author.clone()),
        })
        .expect("add loud note");
    let second_file = second["file"].as_str().expect("second file").to_string();
    let expected_line = format!("[sgian] project notes changed: {second_file}");

    let wait_res: Value = client
        .request(DaemonRequest::Wait {
            pane_id: pane_peer.id.clone(),
            condition: WaitCondition::Text(expected_line.clone()),
            timeout_ms: Some(3_000),
        })
        .expect("wait for prompt line on peer");
    assert_eq!(wait_res["matched"], json!(true), "{wait_res}");

    let peer_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_peer.id.clone(),
        })
        .expect("peer scrollback after notify");
    let peer_text = peer_scroll["scrollback"].as_str().unwrap_or("");
    assert!(peer_text.contains(&expected_line), "{peer_text}");
    assert!(
        !peer_text.contains(secret_body),
        "prompt line must NEVER carry note contents"
    );

    let author_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_author.clone(),
        })
        .expect("author scrollback");
    assert!(
        !author_scroll["scrollback"]
            .as_str()
            .unwrap_or("")
            .contains("[sgian] project notes changed:"),
        "authoring pane must not be notified of its own note write"
    );

    let leased_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_leased.id.clone(),
        })
        .expect("leased scrollback");
    assert!(
        !leased_scroll["scrollback"]
            .as_str()
            .unwrap_or("")
            .contains("[sgian] project notes changed:"),
        "leased pane must not receive unasked input"
    );

    // 4. External file-watch edit also triggers the prompt line (including on
    //    `pane_author`, since nobody declared an origin pane), and duplicate
    //    watch ticks with the same content hash do not double-deliver.
    let notes_dir = repo.path().join(".sgian/projects/feature/notes");
    let outside_tmp = notes_dir.join(".outside.tmp");
    fs::write(&outside_tmp, format!("external body {secret_body}\n")).expect("stage outside note");
    fs::rename(&outside_tmp, notes_dir.join("2026-10-31-outside.md"))
        .expect("publish external note");
    let outside_line = "[sgian] project notes changed: 2026-10-31-outside.md";
    for target in [&pane_author, &pane_peer.id] {
        let wait_res: Value = client
            .request(DaemonRequest::Wait {
                pane_id: target.clone(),
                condition: WaitCondition::Text(outside_line.to_string()),
                timeout_ms: Some(4_000),
            })
            .expect("wait for external watch prompt line");
        assert_eq!(
            wait_res["matched"],
            json!(true),
            "pane {target}: {wait_res}"
        );
    }

    // 5. Turning it back off stops delivery immediately.
    let disabled: Project = client
        .request(DaemonRequest::ProjectUpdate {
            name: "feature".into(),
            goal: None,
            repo: None,
            notify_notes: Some(false),
        })
        .expect("disable notify_notes");
    assert!(!disabled.notify_notes);
    let third: Value = client
        .request(DaemonRequest::ProjectNoteAdd {
            name: "feature".into(),
            title: "Muted again".into(),
            body: "quiet".into(),
            holder: "craig@mac".into(),
            pane_id: None,
        })
        .expect("add third note");
    let third_file = third["file"].as_str().expect("third file");
    thread::sleep(Duration::from_millis(80));
    let peer_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_peer.id.clone(),
        })
        .expect("peer scrollback after disable");
    assert!(
        !peer_scroll["scrollback"]
            .as_str()
            .unwrap_or("")
            .contains(third_file),
        "disabled notify_notes must stop delivery"
    );

    // 6. Durable ledger records `note.notified` with `"by": "sgian"` and
    //    verified hash chains on the dossier.
    let dossier: Value = client
        .request(DaemonRequest::ProjectDossier {
            name: "feature".into(),
            lines: 0,
        })
        .expect("dossier");
    let panes = dossier["panes"].as_array().expect("panes");
    let peer_dossier = panes
        .iter()
        .find(|p| p["id"] == json!(pane_peer.id))
        .expect("peer in dossier");
    assert_eq!(peer_dossier["ledger"]["chain"]["verified"], json!(true));
    let notified: Vec<&Value> = peer_dossier["ledger"]["records"]
        .as_array()
        .expect("peer ledger records")
        .iter()
        .filter(|r| r["type"] == json!("note.notified"))
        .collect();
    assert_eq!(
        notified.len(),
        2,
        "two notifications delivered to peer: {notified:?}"
    );
    assert_eq!(notified[0]["payload"]["by"], json!("sgian"));
    assert_eq!(notified[0]["payload"]["project"], json!("feature"));
    assert_eq!(notified[0]["payload"]["file"], json!(second_file));
    assert_eq!(notified[0]["payload"]["hash"], second["hash"]);
    assert_eq!(notified[1]["payload"]["by"], json!("sgian"));
    assert_eq!(
        notified[1]["payload"]["file"],
        json!("2026-10-31-outside.md")
    );

    daemon.shutdown();
}

/// Regression for the `inotify` idle-tick race where `drain_notes_changes()`
/// could observe a daemon-written note file before `notes_own_writes` recorded
/// its hash (while `ledger_record` was fsyncing), delivering a spurious
/// `[sgian] project notes changed:` prompt to the authoring pane.
#[cfg(unix)]
#[test]
fn own_note_writes_never_notify_author_under_rapid_watcher_burst() {
    let repo = tempfile::tempdir().expect("tempdir");
    fs::create_dir(repo.path().join(".git")).expect("mark the repo");
    let config = Config {
        shell: Some("/bin/cat".into()),
        shell_args: Some(vec![]),
        ..Config::default()
    };
    let daemon = TestDaemon::spawn(config);
    let client = daemon.client();
    let initial: WorkspaceSnapshot = client
        .request(DaemonRequest::BootstrapWorkspace)
        .expect("bootstrap");
    let pane_author = initial.panes[0].id.clone();
    let pane_peer: Pane = client
        .request(DaemonRequest::CreatePane {
            cwd: None,
            title: Some("peer".into()),
            profile: None,
        })
        .expect("peer pane");

    let _: Project = client
        .request(DaemonRequest::ProjectCreate {
            name: "burst".into(),
            goal: Some("watcher race check".into()),
            repo: Some(repo.path().display().to_string()),
            notify_notes: true,
        })
        .expect("create project");
    for id in [&pane_author, &pane_peer.id] {
        let _: Value = client
            .request(DaemonRequest::ProjectAssign {
                name: "burst".into(),
                pane_id: id.clone(),
            })
            .expect("assign");
    }

    // Concurrent same-title burst exercises both `notes_io_gate` filename
    // collision serialization and the watcher own-write suppression window.
    let mut handles = Vec::new();
    for idx in 0..4 {
        let worker_client = daemon.client();
        let author = pane_author.clone();
        handles.push(thread::spawn(move || {
            let mut last_file = String::new();
            for step in 0..5 {
                let res: Value = worker_client
                    .request(DaemonRequest::ProjectNoteAdd {
                        name: "burst".into(),
                        title: "Burst note".into(),
                        body: format!("worker {idx} step {step}"),
                        holder: "lead-agent".into(),
                        pane_id: Some(author.clone()),
                    })
                    .expect("concurrent note add");
                last_file = res["file"].as_str().expect("file").to_string();
            }
            last_file
        }));
    }

    let mut last_files = Vec::new();
    for handle in handles {
        last_files.push(handle.join().expect("worker join"));
    }
    for file in &last_files {
        let expected = format!("[sgian] project notes changed: {file}");
        let wait_res: Value = client
            .request(DaemonRequest::Wait {
                pane_id: pane_peer.id.clone(),
                condition: WaitCondition::Text(expected),
                timeout_ms: Some(4_000),
            })
            .expect("wait on peer");
        assert_eq!(wait_res["matched"], json!(true), "{wait_res}");
    }

    // Let at least two 100ms accept-loop idle ticks drain any trailing watch events.
    thread::sleep(Duration::from_millis(250));

    let author_scroll: Value = client
        .request(DaemonRequest::GetScrollback {
            pane_id: pane_author.clone(),
        })
        .expect("author scrollback");
    assert!(
        !author_scroll["scrollback"]
            .as_str()
            .unwrap_or("")
            .contains("[sgian] project notes changed:"),
        "authoring pane must never be notified during concurrent burst"
    );

    let dossier: Value = client
        .request(DaemonRequest::ProjectDossier {
            name: "burst".into(),
            lines: 0,
        })
        .expect("dossier");
    let panes = dossier["panes"].as_array().expect("panes");
    let author_dossier = panes
        .iter()
        .find(|p| p["id"] == json!(pane_author))
        .expect("author in dossier");
    let author_notified = author_dossier["ledger"]["records"]
        .as_array()
        .expect("author ledger")
        .iter()
        .filter(|r| r["type"] == json!("note.notified"))
        .count();
    assert_eq!(author_notified, 0);

    let peer_dossier = panes
        .iter()
        .find(|p| p["id"] == json!(pane_peer.id))
        .expect("peer in dossier");
    let peer_notified = peer_dossier["ledger"]["records"]
        .as_array()
        .expect("peer ledger")
        .iter()
        .filter(|r| r["type"] == json!("note.notified"))
        .count();
    assert_eq!(peer_notified, 20);

    let notes_dir = repo.path().join(".sgian/projects/burst/notes");
    for entry in fs::read_dir(&notes_dir).expect("read notes dir") {
        let name = entry
            .expect("dir entry")
            .file_name()
            .to_string_lossy()
            .to_string();
        assert!(
            !name.starts_with('.'),
            "staging dotfile leaked in notes dir: {name}"
        );
    }

    daemon.shutdown();
}
