# Worktrees, diff review and checkpoints

Status: built in the daemon, `sgian ctl` and the web client (2026-12),
including review comments sent to an agent and the pull request loop, and a
Review window in the native macOS client with line comments and the same
pull request loop. The native Windows client does not have them yet; what is left is listed at the end.

## Why

Two agents working on one checkout overwrite each other, and a person
reviewing an agent's work needs to see what it changed and be able to take a
turn back. Three pieces cover that, each usable on its own from `sgian ctl`:

- a **worktree** gives a pane its own checkout and branch;
- a **diff** shows what changed in a pane's checkout, at the granularity a
  reviewer wants (uncommitted, staged, the whole branch, or one turn);
- a **checkpoint** snapshots a checkout so a turn can be reviewed alone and
  undone.

The daemon runs the user's own `git` (`src-tauri/src/git.rs`) rather than
linking a library, so hooks, config, credential helpers and LFS behave as
they do in the user's shell. Every call strips the variables that would
point git at another repository.

## Worktrees (`worktree.rs`)

A managed worktree lives at `<root>/<repo>-<id>/<name>`. `<root>` is the
`worktree_dir` config key, or the app-support `worktrees` directory; `<id>`
is eight hex digits of the SHA-256 of the repository's common git directory.
Worktrees are outside the repository: nothing to add to `.gitignore`, and no
tool that walks the repository finds a second copy.

Creating one cuts a new branch (named after the worktree unless told
otherwise) from a base: the one given, else the remote's default branch,
else the current branch. The branch is created `--no-track`, so a first
`git push` cannot land on the base, and the base is recorded in
`branch.<name>.sgian-base` for the branch diff. An existing branch is
checked out as it is.

Ignored files a checkout needs are copied from the main checkout when the
repository lists them in `.worktreeinclude`: one literal relative path per
line, `#` comments, no patterns. Only paths git ignores are copied. A listed
path that is tracked, missing, a symbolic link, or outside the repository is
skipped, and the response says why. The list itself must be a regular file.
Sgian checks every source and destination directory, refuses links and Windows
reparse points, and creates new files exclusively. On Unix the copy opens each
component relative to an open directory with symbolic link following disabled.

## Setup script (`worktree_setup.rs`)

A fresh worktree often needs work before it is usable: installing
dependencies, generating files, building once. A repository can list that
in `.worktreesetup` at its root, a `/bin/sh` script read from the new
worktree, so each branch runs its own version.

A setup script is code from anyone who can push to the repository, and it
runs with the person's own permissions, so it never runs until they have
read it and approved that exact content:

- When a worktree is created, an unapproved script is returned with it
  (`setup`: `approved: false`, the `hash` and the `content`) and nothing
  runs. `sgian ctl worktree create` prints it, with the command that
  approves it; the macOS Review window shows it in place of the diff, with
  its hash, and approves exactly that hash.
- `worktree_setup` with `approve` set to the script's SHA-256, as shown,
  records the approval and runs it. A different hash is refused, so a
  script edited after it was read cannot be approved by mistake.
- An approval is for that content in that repository. Later worktrees whose
  script has the same content run it on creation; a script changed on any
  branch asks again. `skip_setup` on `worktree_create` (`--no-setup`)
  leaves it alone.

An approved script runs in a new shell pane in the worktree, titled
`setup NAME`, so its output is visible and it can ask questions. The bytes
that were hashed are staged as a private copy in the workspace's data
directory, named by the hash, and the copy is what runs. A wrapper prints a
heading, runs the copy, reports success or the exit status, then becomes the
person's configured shell; restarting that pane starts the shell alone, so
the script never runs twice by accident. The script sees
`SGIAN_WORKTREE_NAME`, `SGIAN_WORKTREE_PATH` and `SGIAN_REPO_ROOT` (the main
checkout, for copying files from it). A symbolic link, a file over 64 KiB
or one that is not UTF-8 is refused. A setup problem on creation is reported
in `setup.error`; the worktree is created regardless.

Approvals live in `worktree-setup.json` in the workspace's data directory,
readable only by the person, keyed by repository; deleting an entry revokes
it. A damaged file is an error, never an empty list. Concurrent approvals
serialize on a separate lock file. Each approval update and staged script is
written to a unique private file and synced before atomic replacement. Each approval
(`worktree.setup_approved`) and run (`worktree.setup_started`) is recorded
in the repository's ledger, and the run in its pane's as well. Setup scripts
run on macOS and Linux; on Windows they are refused for now.

A pane is started in a worktree with a `cwd` on `create_pane` or
`create_agent_pane`, persisted with the workspace. Such a pane also gets
`SGIAN_WORKSPACE`, so `sgian ctl` run inside it reaches the daemon that owns
it rather than treating the worktree as a workspace.

Removal is refused while the worktree has uncommitted work or a pane
started in it, unless forced. A forced removal closes those panes first: a
pane left in a deleted directory can do nothing useful, and on Windows its
open handle would block the removal. It is refused before any pane closes
when the worktree is locked, or when it holds every open pane (one must stay
open). Deleting the branch is a separate flag and
uses `git branch -d`: a branch with unmerged commits is kept and reported,
never force-deleted. Worktrees the daemon did not create are listed but
never removed.

## Diffs (`gitdiff.rs`)

| scope         | from                   | to           |
| ------------- | ---------------------- | ------------ |
| `uncommitted` | `HEAD`                 | working tree |
| `staged`      | `HEAD`                 | index        |
| `unstaged`    | index                  | working tree |
| `branch`      | merge-base(base, HEAD) | working tree |
| `range`       | a checkpoint           | a checkpoint, or the working tree |

A diff that ends at the working tree includes untracked files, because an
agent's new files are most of what a reviewer needs and plain `git diff`
omits them. They are added with intent-to-add to a scratch copy of the
index, which is deleted afterwards; the user's index is never written.

The response is a file list (status, old path for a rename, line counts,
binary flag), totals, and the unified patch. The patch is cut at 2 MiB and
the list at 5,000 files, with `truncated` set; a client asks again per path.

## Checkpoints (`checkpoint.rs`)

A checkpoint is a commit no branch points at, held by a hidden ref,
`refs/sgian/checkpoints/<scope>/<sequence>`. `<scope>` is derived from the
working tree's path, so each worktree has its own series. Hidden refs do not
appear in `git branch`, are not pushed by default, and keep their objects
alive until deleted. A working tree keeps its latest 200.

Capture builds the tree in a scratch index (`git add -A`: untracked files
in, ignored files out) and commits it with `commit-tree`. The branch, the
index and the files are untouched. An unchanged tree returns the latest
checkpoint instead of a duplicate.

Restore first captures the current state, so a restore can be undone by
restoring that checkpoint. Before changing files it checks for paths in
the target that are missing from the undo tree. It refuses to overwrite
ignored work, including a file or link blocking a parent directory or
an unrecorded file inside a directory that would become a file. Move
the conflicting work to a safe location before retrying. Restore leaves
the index alone. The response includes the undo ID, a count of files
removed and a bounded preview of their paths.

Panes are checkpointed automatically at the start of each agent turn. For a
chat-style agent pane that is just before a message is sent to it. For an
agent running in an ordinary shell pane it is the `UserPromptSubmit` report
from the agent's hook (`sgian ctl hook`), so it needs the hook installed.
`auto_checkpoint` controls which panes: `worktrees` (default; panes started
in their own directory), `all`, or `off`. A shell that has changed directory
is followed, but never out of the worktree its pane was given.

The capture is synchronous and best effort: outside a git repository, or on
failure, the turn still goes ahead. Automatic capture shares a 10-second
Git deadline across discovery, the snapshot and ref operations. If capture
times out, the pane's ledger gets a `checkpoint.skipped` record with the
reason. An explicit capture uses the normal Git read deadline.

Removing a managed worktree deletes its checkpoints.

## Commit, push and pull requests (`ship.rs`)

The last step of a review is getting the work out. Commit and push use the
user's own `git`, so hooks, signing and credential helpers behave as in
their shell. Pull requests use the user's own `gh`, signed in as they signed
it in; the daemon never reads a token. `gh` is found through
`SGIAN_GH_BIN`, then `PATH`, then (on macOS, where an app started from the
Dock does not get the shell's `PATH`) Homebrew's two locations. When the
push remote's URL names a GitHub-style host, `gh` is given `--repo` for it,
so a second remote or a fork cannot make it guess.

- `git_branch_status` reads where the branch stands: upstream, ahead and
  behind, the remote's default branch, the base a pull request would go
  into (the base recorded when the worktree was cut, without its remote
  prefix), the commits since that base, and why a push would be refused.
- `git_commit` commits every change (`git add --all`: untracked files in,
  ignored ones out), or with `staged_only` only what is staged. The message
  goes through a file, so it arrives exactly as written. The repository's
  hooks run; a refusing hook fails the request with its output, and nothing
  is committed.
- `git_push` pushes the checked-out branch to the same name on its remote,
  setting the upstream on a first push. It never forces: a rejected push
  fails with git's message and the remote keeps what it had. It refuses a
  detached HEAD, a branch whose upstream has another name, and the remote's
  default branch, which takes changes through review. A failed or timed-out
  lookup of the remote, upstream or default branch stops the push. An
  upstream is set only if the branch has no configured merge target.
  Default branch detection uses the local `refs/remotes/<remote>/HEAD`.
  When that ref is absent, as with a newly added remote, Git has no local
  default to protect. Set the remote HEAD to enable this check.
- `pr_create` opens a pull request from the pushed branch (it refuses one
  with commits not yet pushed) into `base`, by default the base above. The
  description goes through a file for the same reason as a commit message.
- `pr_status` returns the branch's pull request and its checks, from GitHub
  Actions runs and commit statuses alike, each `pending`, `passed`,
  `failed`, `cancelled`, `skipped` or `neutral`, with the Actions job when
  there is one. `pull_request` is null when the branch has none.
- `pr_check_log` returns the end of a failed Actions job's failed steps
  (`gh run view --log-failed`): at most 200 lines and 16 KiB, each step
  headed `== step ==`, with timestamps, colour codes and other control
  characters removed.

The daemon allows five minutes for a commit or push, including discovery,
and one minute per `gh` command. Push safety checks have a 20-second limit
within the push budget. A diff shares one 20-second deadline across target
selection, planning and execution. Worktree listing also shares one deadline
across all checkouts. Each request has its own connection.

The daemon drains both output pipes while each Git or GitHub CLI command runs.
It retains at most 8 MiB of general output and the last 64 KiB of diagnostics.
An oversized successful structured response fails instead of returning partial
records. Patch previews keep the first 2 MiB. Failed job logs keep the last
64 KiB before cleanup and the last 16 KiB after cleanup. Both previews report
truncation. Deadlines include time spent waiting for pipes inherited by
helpers. On timeout the daemon terminates the Unix process group or Windows job.
Each commit message or pull request description uses a separate private file
that is removed when the command returns.

A check's log is the build's output, which anyone who can push to the
repository can shape, so it is never sent to an agent on its own. The web
client shows it first. Sending it is a separate click, and the message
tells the agent the log is data, not instructions, and quotes it in a fence
longer than any run of backticks inside it, so the log cannot end its own
quotation.

## Permissions

`worktree_list`, `git_diff`, `checkpoint_list`, `git_branch_status` and
`pr_status` need the read scope; the rest need write. A hook report from a
credential needs write already, so a read-only credential cannot cause a
checkpoint. Reading a check's log needs write: it is only of use for
sending to an agent, which needs write anyway, and a read-only view should
not reach further into GitHub than the pull request's own page.

Every change is recorded in a ledger kept per repository, shared by all its
worktrees. Its key is `git-` and 12 hex digits of the SHA-256 of the
repository's common git directory; responses carry it as `ledger`, and
`sgian ctl ledger <key>` reads it. The record types are `worktree.created`,
`worktree.removed`, `worktree.setup_approved`, `worktree.setup_started`,
`checkpoint.created`, `checkpoint.restored`, `checkpoint.cleared`,
`git.committed`, `git.pushed` and `pr.created`. When a pane was the target, or was closed by a forced
removal, the same record also goes in that pane's ledger, which is what a
project ledger gathers. The structured daemon log events remain.

## Web client (`ui/src/review.js`, `ui/src/review-panel.jsx`)

Review opens from the toolbar or the command palette, on the active pane's
worktree when it has one. It lists the worktrees, the changed files with the
selected file's diff, and the checkpoints, and can create a worktree with a
pane in it, remove one, and save, compare against and restore checkpoints.

Removing and restoring take a second click that says what will be lost.
`force` covers closing panes and discarding changes alike, so the panel reads
the worktree again at that moment and stops if the cost is no longer the one
that was confirmed.

The combined patch is fetched once and split by file. When it was cut at its
size limit, the files missing from it are fetched one at a time.

Line comments: `+` beside a diff line opens a comment on it. A removed line
is anchored by its old number, anything else by its new one, and each line
holds one comment. Comments belong to the worktree they were written in and
stay in the page's memory while the panel is closed; they are dropped when
that worktree is removed, and are not saved anywhere else. Send puts them in
one message, by file and line, each quoting its line (cut at 200
characters), and goes to the pane picked: the panes started in that worktree
come first, an agent among them by default. Delivery uses the paths a person
typing would use, so the pane's lease applies:

- a chat agent gets `send_agent_message`, or the text in its draft while a
  turn is running;
- a terminal gets the text pasted at its prompt, without Enter, for the
  person to read and submit. A terminal that has not turned bracketed paste
  on is refused, because each line would arrive as its own Enter and a shell
  would run them.

Sent comments are cleared and the panel closes on that pane; if delivery
fails they are kept. Sends are not written to a ledger.

The Branch section commits all changes with a message, pushes, and opens a
pull request, pushing first when the branch has commits the remote lacks.
It suggests a title and description from the commits since the base: one
commit's subject, or the branch name and a list of subjects. The pull
request is read through `gh` when the panel opens or the worktree changes,
and on request, not on every refresh, because it goes over the network. Its
address is shown as text with a Copy button: the app has no way to open an
outside link. A failed check's Log button shows the log in place of the
diff, with the same pane picker as comments.

The served page names a pane or a managed worktree, never a repository path:
`git_diff` is a read, and a read-only view could otherwise diff any
repository on the desk machine. A read-only view can see uncommitted and
untracked (not ignored) files in the workspace's repository; every change
needs `--allow-management`.

## macOS client (`apps/macos/Sources/SgianMac/Review`)

Review Changes (toolbar, Pane menu, ⌥⌘R or the command palette) opens a
sheet over the workspace. It starts on the worktree the selected pane works
in, showing its uncommitted changes. On the left: the worktrees, with
buttons to start an agent or shell in the selected one, to remove it, and to
create one (starting an agent, a shell or nothing in it); the changed files;
the comments; and the checkpoints, each of which can show the changes since
it or be restored. On the right, the selected file's diff.

Removing a worktree and restoring a checkpoint ask first, and the removal
question says what it would destroy (uncommitted changes, panes). The list is
read again just before a removal, and the removal is refused if what it would
destroy changed since the question was asked.

`+` beside a diff line opens a comment on it; a removed line is commented on
by its old number, anything else by its new one. Comments are kept per
worktree until sent and survive closing the sheet; those of a worktree that
is gone are dropped. They are sent together, as one message, to a pane you
pick, by default the first agent pane started in that worktree. A chat agent
gets the message, or has it added to its draft while a turn runs. A terminal
gets it as a bracketed paste, unsubmitted; a terminal not in bracketed-paste
mode is refused, because each line would reach the program as its own Enter.
The sheet then closes on that pane.

A Branch section under the files says where the branch stands against its
remote. With uncommitted changes it offers a commit of all of them (the
message box commits with ⌘↩); with commits the remote lacks, a push; on a
branch with no pull request, a form to open one, filled in from the commits
(one commit's subject, else the branch name and a list), into the base the
worktree was cut from, pushing first when needed. An open pull request shows
its state, a link to open or copy, and its checks. A failed GitHub Actions
check has a Log button: its log replaces the diff, to be read first, and can
then be sent to a pane in the same words the web client uses, fenced as the
build's output and not instructions. Nothing is sent without that step.

A worktree created with an unapproved `.worktreesetup` shows the script in
place of the diff, with its SHA-256, and runs nothing. Approve sends exactly
that hash, so a script edited after it was shown is refused and can be read
again; Skip leaves it unapproved. A pane asked for with the new worktree
(agent or shell) starts only after that choice, so an agent does not begin
in a worktree whose setup has not run. Run setup on a managed worktree runs
an approved script in its own pane, or shows one that changed.

Review requests run off the client's serial request queue, each on its own
connection. Most wait 60 seconds; a commit or push waits six minutes (the
daemon allows five) and a `gh` request two, so a slow diff never holds up terminal
input. `ReviewModel` drops an answer meant for a worktree or scope no longer
shown. Parsing and wording follow the web client's `ui/src/review.js`, so
both clients read a diff and phrase a comment the same way.

## Not built yet

1. A diff pane and worktree controls in the native Windows client.
2. Comments on a range of lines, and a record of sent comments in the ledger.
3. Pull requests on hosts other than GitHub.
4. Setup scripts on Windows, and approving one from the web client.
