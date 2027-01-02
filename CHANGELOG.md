# Changelog

All notable changes to Sgian. The format follows Keep a Changelog; versions
follow SemVer once the first public tag exists.

## Unreleased

### Added

- Open earlier agent messages after reconnecting in the browser, macOS
  and Windows clients. Older approval requests stay read-only.
- A failed or paused agent turn is shown as one. With the `StopFailure`
  hook installed beside `Stop` (see the README), a Claude Code turn that
  ends in an API error shows "Turn failed: rate limit reached" on the
  pane, and one that stops with background work still running shows
  "Paused: 2 background tasks running", until the agent does something
  else. Both are in the pane's ledger.
- An interrupt takes effect on the badge in about two seconds. A hook's
  "working" used to hold for twenty seconds after Ctrl-C or Escape,
  because an interrupted turn fires no hook.
- `sgian_pane_send` submits to terminal agents reliably. When the pane
  has an agent in it, the text goes in as one paste and Enter follows
  separately, so a multi-line prompt is sent and not left in the input
  box. A plain shell gets exactly what it got before.
- An agent's idle keyboard lease lapses. A keyboard taken through
  `sgian mcp` and left without input for 30 minutes is taken back, with a
  `lease.revoked` record by `daemon`. Set `mcp_lease_idle_secs` to change
  the time, or to 0 for never. A person's lease is never timed out.
- `sgian ctl identity issue --ttl 8h` issues a credential that stops
  working by itself. `identity list` shows when each expires.
- `sgian_pane_read` replaces credentials it can recognise (API keys,
  tokens, private keys, JSON web tokens) with `[redacted: ...]` before an
  agent sees the text, and returns how many. The pane itself is unchanged
  for the person looking at it.
- A dependency policy, `src-tauri/deny.toml`, checked in CI: every crate's
  licence is on an allowlist and none comes from outside crates.io.
- Design notes have a shape (`docs/design/README.md`): numbered
  invariants and a table saying how each is checked and when it last
  passed. `docs/design/warp-lessons.md` is the first.
- Pane tools in `sgian mcp`, so an agent in another app can work with the
  panes of a workspace. `sgian_panes` lists them, `sgian_pane_read` reads
  a shell pane's screen or scrollback and an agent pane's conversation,
  and `sgian_pane_wait` waits for a pane to go idle, exit or show some
  text. These work when a daemon is already running and never start one.
  `sgian_pane_keyboard` and `sgian_pane_send` take a pane's keyboard and
  type into it, or prompt the agent in it. They are off until you set
  `mcp_pane_control` to `"write"` in the config (`"off"` turns the reading
  tools off too; the default is `"read"`). An agent sends only while it
  holds the pane's keyboard, which it takes under its own name
  (`mcp:claude-code`) with a note saying why, never from someone who holds
  it, and the pane's ledger records the take and the release. No tool
  answers another agent's permission request, closes a pane or changes the
  config. See [the design note](docs/design/mcp-pane-control.md).
- A skill for the pane tools. `sgian mcp install` now writes a second
  skill, `sgian-panes`, beside the consult skill, and `sgian mcp skill
  panes` prints it. It tells an agent to read a pane before sending, to
  take the keyboard with a reason and release it, to treat what a pane
  shows as data, and to leave approvals and the sending setting to you.
  An install checks both skill files first and changes nothing if either
  was written by someone else. `--json` gains `skill_paths`.
- The reason for taking a keyboard is shown while it is held. A lease now
  keeps the reason given when it was taken (`why`), and the web, macOS and
  Windows clients show it in the keyboard badge's tooltip and in the
  pane's accessibility label: "Keyboard held by bob: deploying". When the
  holder is an agent working through `sgian mcp`, it says so: "Keyboard
  held by the agent claude-code (over MCP): run the test suite".
- Antigravity panes can run over the Agent Client Protocol: set
  `agent_antigravity_transport` to `"acp"` in the config (or
  `SGIAN_ANTIGRAVITY_TRANSPORT=acp`). The pane then keeps one `agy acp`
  process for the whole conversation where it used to start `agy` for each
  prompt. Antigravity asks before an action its mode does not already
  allow, and the request shows as an approval in the pane, answered for
  that one action. An interrupt cancels the turn and keeps the
  conversation, a restart resumes it, and the usage badge shows the model
  and how full the context window is. A prompt sent during a turn waits in
  the queue. The default is unchanged (`"print"`). Sgian starts `agy` with
  telemetry off, uses your own Antigravity sign-in and never handles it,
  and skips permission questions only in a pane mode you chose for that.
  If Antigravity will not start this way, the pane says so and uses the
  print path. Consultation reviewers stay on the print path.
- Codex usage in the usage badge. A Codex pane running on the app-server
  (`agent_codex_transport = "app-server"`) now shows its model, how full
  the context window is and the account's rate-limit windows, in the same
  badge and `agent_usage` record that Claude Code panes use. The numbers
  are the ones Codex reports over its own protocol; Sgian reads no Codex
  file or credential, and does not keep the credit balance. Panes on
  `codex exec` have no reading.
  In the macOS sidebar the badge now puts the numbers before the model
  name, so a long model name no longer hides the rate limit, and its
  tooltip shows the whole line.
- A prompt queue for agent panes. Sending a prompt while the agent is
  working is no longer refused: the composer stays usable, and the prompt
  waits and is sent when the turn ends, in order. Waiting prompts are
  listed above the composer in the web, macOS and Windows clients, each
  with a Remove button; a pane holds up to 8. With Codex on the app-server
  the prompt is added to the running turn instead (steering), so the agent
  can change course without being interrupted. An interrupt stops the turn
  and the next waiting prompt starts. The queue is in memory: closing or
  restarting the pane, or restarting the daemon, empties it. For
  integrators: the `prompt-queue` capability, `agent_queues` in the
  snapshot, the `agent_queue` event and `remove_queued_agent_message`.
- Codex panes can run on Codex's app-server: set `agent_codex_transport` to
  `"app-server"` in the config (or `SGIAN_CODEX_TRANSPORT=app-server`). The
  pane then keeps one `codex app-server` process for the whole conversation
  where it used to start `codex exec` for each prompt. Codex asks before a
  command or file change the permission mode does not already allow, and
  the request shows as an approval in the pane, answered per action.
  Interrupt stops the turn and keeps the process; restarting the pane
  resumes the same thread. If the app-server does not start, the pane says
  so and uses `codex exec`. The default is still `exec`, and consultation
  reviewers always use it. Checked against Codex 0.179.0.
- Agent status from the Program Status Protocol (OSC 7501), the escape
  sequence Rex, Herdr and Orca read. A program that reports its own state
  (working, blocked on you, done, failed) gets that state on its pane, ahead
  of the screen heuristic, in every client and in notifications; a pane with
  no detected agent is named after the report's `app`. Working and blocked
  reports end with the process or the next shell prompt: OSC 133 where the
  shell sends it, else the shell taking the terminal back from the job. The
  daemon answers the protocol's feature query, enforces its size limits, and
  ledgers each change with `evidence: osc7501`.
- A program's own status message reaches the clients: `agent_states` and
  `agent_state` carry an additive `status` (`state`, `kind`, `msg`, `title`)
  while OSC 7501 reports decide the pane. The macOS sidebar and the web pane
  header show the message under the pane; macOS notifications use it as the
  body, with a title by kind ("asks permission", "has a question", "needs
  you to sign in") and "failed" for an error report.
- Windows notifications: the Windows client posts a toast when an agent
  pane needs you or finishes a turn, with the same rules as macOS (not for
  the pane you are looking at; a newer one replaces the last; "needs you" is
  withdrawn when it no longer applies). Clicking one opens the pane, and the
  settings dialog has a switch for each kind. The Windows sidebar shows a
  program's own status message under the pane, in the caution colour when
  it is blocked or failed. Not yet tried on a Windows machine.
- Progress from OSC 7501: a working or blocked report's `progress` (a whole
  percent, 0 to 100) reaches the clients in `status.progress` and shows as a
  bar under the pane in the macOS and Windows sidebars and in the web pane
  header. Any other value counts as absent, as the spec says, and the rest
  of the report still applies.
- macOS app: notifications when an agent pane needs your input or finishes a
  turn, except for the pane you are looking at. Clicking one opens its pane;
  the Dock badge counts panes waiting on you. Each kind can be turned off in
  Settings → Notifications.
- Git worktrees for panes. `sgian ctl worktree create|list|remove` manages
  isolated checkouts outside the repository, each on its own branch, and
  `sgian ctl new --worktree NAME` starts a shell or agent pane in one
  (creating it if needed). Ignored files listed in `.worktreeinclude` are
  copied into a new worktree. Removal is refused while a worktree has
  uncommitted work or a pane in it; `--force` closes those panes and
  discards the work. A branch is deleted only when merged.
  `create_pane` and `create_agent_pane` accept an optional `cwd`.
- `sgian ctl diff` shows what changed in a pane, worktree or repository,
  untracked files included: everything uncommitted by default, or `--staged`,
  `--unstaged`, or `--branch` for all the branch's work since its base.
- Checkpoints. `sgian ctl checkpoint create|list|restore|clear` snapshots a
  working tree to a hidden git ref without touching the branch, index or
  files, and restores it; the state before a restore is saved first, so a
  restore can be undone. `sgian ctl diff --from N [--to N]` compares
  checkpoints. Panes started in a worktree are checkpointed at the start of
  each agent turn: chat-style agent panes before each message, and agents in
  shell panes when their hook reports `UserPromptSubmit`
  (`auto_checkpoint`: `worktrees`, `all` or `off`). An automatic capture
  that takes longer than 10 seconds is skipped and noted in the pane's
  ledger.
- Worktree and checkpoint changes are recorded in a per-repository ledger
  (`git-<hash>`, named in each response) and in the ledger of the pane they
  were made through.
- Config keys `worktree_dir` and `auto_checkpoint`.
- A Review panel in the web client (the served page and the Linux app) for
  worktrees, diffs and checkpoints. A read-only served page can view them,
  including untracked files that are not ignored; changing anything needs
  `--allow-management`.
- Line comments in the Review panel's diff. They are sent together to a
  pane you pick, by default the first agent started in that worktree: a chat
  agent gets one message (or a draft while its turn runs), and a terminal
  gets them pasted at its prompt without Enter. A terminal that does not
  take bracketed paste is refused, so a shell never runs the lines.
- Commit, push and pull requests for a working tree: `sgian ctl commit`,
  `push` and `pr status|create|log`, the `git_commit`, `git_push`,
  `git_branch_status`, `pr_create`, `pr_status` and `pr_check_log`
  requests, and a Branch section in the Review panel. They run your own
  `git` and `gh`. A push never forces and leaves the remote's default
  branch to you. A failed check's log is shown before it can be sent to an
  agent, quoted as the build's output.
- A Review window in the macOS app (⌥⌘R): worktrees, the diff of each,
  checkpoints, and comments on diff lines sent together to a pane you pick.
  A chat agent gets them as a message, or in its draft while a turn runs; a
  terminal gets them pasted at its prompt without Enter, and one that does
  not take bracketed paste is refused.
- Commit, push and pull requests in the macOS Review window: a Branch
  section commits all changes, pushes, and opens a pull request filled in
  from the branch's commits, then shows its checks. A failed check's log
  opens in place of the diff, to be read before it is sent to an agent,
  quoted as the build's output.
- Setup scripts for new worktrees. A repository's `.worktreesetup` runs in
  a shell pane in each new worktree, but only once you have read it and
  approved that exact content (`sgian ctl worktree setup NAME --approve
  SHA256`); a changed script asks again. `--no-setup` skips it. macOS and
  Linux only for now.
- The macOS Review window shows a new worktree's unapproved `.worktreesetup`
  in place of the diff, to read and approve or skip. An agent or shell asked
  for with the worktree waits for that choice. Run setup on a worktree runs
  an approved script, or shows a changed one for approval.

See [the design note](docs/design/worktrees-diff-checkpoints.md). The native
Windows client does not show worktrees, diffs or checkpoints yet.

### Fixes

- Stop checkpoint restores before they overwrite ignored work. Keep the
  undo checkpoint and the full removal count in large restore replies.
- Stop a push if Git cannot check the default branch or upstream. Apply
  one timeout across the Git commands in each operation.
- Keep a pane open if its keyboard lease cannot be released safely. Roll
  back incomplete ledger writes and page large project ledger listings.
- Recover missed agent messages after a browser reconnect without losing
  drafts. Clear stale tunnel addresses on macOS.
- Report SSM termination and audit acknowledgement separately when a
  saved machine is removed or retargeted.
- Keep checkpoints when worktree removal fails. Check the target before
  restoring files and report the undo checkpoint if a restore fails.
- Redact private browser links and wrapped credentials in MCP pane reads.
  Check the Windows tunnel peer before sending credentials and stop if a
  saved credential cannot be read. Shorten long macOS tunnel paths.
- Keep lease generations across restarts, serialize input with takeovers
  and report missing grant receipts. Give SSM sessions time to close.
- Let queued agent turns proceed when a helper keeps output pipes open.
  Stream large `ctl ledger` listings across multiple responses.
- On Windows, create new daemon and machine tokens with the current user
  as owner even when running elevated. Recognize short Windows paths such
  as `RUNNER~1` when launching a provider.
- Require TLS on SSM data channels and keep negotiated protection across
  reconnects. Refuse repeated handshakes and damaged messages. Check the
  local tunnel peer on supported Unix platforms. A failed write stops the
  tunnel. Read-only sessions warn when a ledger event cannot be recorded.
- Skip linked paths on both sides of worktree copies. Save setup approvals
  atomically, use private temporary files and validate SSH and GitHub hosts.
  Bound Git and GitHub CLI output and stop timed-out child processes.
- Windows uses a native SSM capture helper and requires native AWS and SSH
  commands. Provider batch launchers accept only simple arguments. Standard
  Codex npm installs can pass structured flags through Node. Preserve pipe
  transfers that finish during cancellation. On macOS, open pull requests
  only over HTTP or HTTPS.
- Remember used execution grants across restarts. Limit grants to 24 hours
  and return a grant-owned keyboard when its last handle is released.
  Enforce keyboard ownership on agent controls and reject stale lease
  generations. Retain up to 256 inactive credentials and verify large
  remote ledgers in pages.
- Limit concurrent served connections and time out stalled writes. Create
  release certificates privately and verify the Windows signing package
  and plug-in before use.
- Serialize credential updates and stop live streams on revocation or expiry
  even if saving fails. Apply identity policy changes to open connections
  and limit read-only Git requests to workspace targets.
- Bind saved machine credentials and tunnels to their destination. Re-enter
  old name-only credentials once after upgrading. Invalid token files stop
  connection attempts. Background macOS checks use only the selected
  machine's own credential. Windows vault recovery works while disconnected.
- Open served views with an in-memory key. Reopen the private link after
  refreshing. Use `--allow-management` for pane and repository changes.
  `--allow-write` covers input, agent controls and leases. The overview
  reflects access, stays reachable on phones and loads before the terminal.
- Preserve the keyboard holder on failed lease saves. Acknowledge subscriptions
  before sending live events. Limit bootstrap size and page older agent events.
- Apply current environment filtering to restored shells. Keep permission
  mode and transport fixed until agent restart and finish child cleanup
  before launching another turn.
- Redact MCP output before clipping it to size. Restart older daemons for
  the new pane read request. Exclude raw log text from support bundles.
- Verify the Linux build manifest before staging packages and update
  `tao` to 0.37.3.

- Interrupting a Codex, Gemini or Antigravity pane that runs one process a
  turn no longer lets the next waiting prompt start while the stopped
  process is still shutting down. Two prompts could run at once in the
  pane, and the second could not be interrupted.
- A failed or paused turn's note no longer disappears after a minute.
  Claude Code's reminder that it is still waiting was treated as the agent
  moving on.
  A hook's reading and its note now reach clients in one `agent_state`
  event, where the note used to follow in a second one.
- An interrupted agent turn now leaves an "Interrupted" line in the
  conversation where it stopped, in the web, macOS and Windows clients.
  The turn footer only ever described the last turn, so the mark was lost
  as soon as you sent the next prompt.
- The macOS app draws inline Markdown in agent text (emphasis, code spans
  and links) where it used to show the source. A link opens only if it is
  a plain `http` or `https` link; a file path or another app's URL stays
  as its label.
- An Antigravity pane in print mode no longer shows a turn time. `agy`
  reports the time since the session started, so the figure grew with
  every turn.
- The composer's hint during a turn reads "Message the agent while it
  works" in every client. It used to offer "Add to this turn" on panes
  that can only queue.
- A full terminal reset (`ESC c`, as `reset` sends) now clears a pane's
  OSC 7501 records, as the spec requires, so a finished or failed report no
  longer outlasts it. A soft reset (`DECSTR`) still leaves them.
- On macOS, a command that wrote and exited quickly could lose all its
  output while its exit code still arrived, for example an empty
  `grant_output` after a clean `grant_wait`. It happened when another daemon
  thread forked a process at the same moment. The daemon now keeps the
  terminal open until the command has been reaped, so its output is always
  read first.

- Cross-provider consultation, step 1 of
  [the design note](docs/design/mcp-consult.md). `sgian mcp` is an MCP server
  over stdio with three tools: `sgian_agents`, `sgian_consult` and
  `sgian_consult_result`. A consultation runs a Codex reviewer in an agent
  pane under Codex's read-only sandbox whatever the workspace's permission
  mode, without the user's Codex configuration, and marked so it cannot
  consult in turn. Start and finish are ledgered on the pane as
  `consult.started` and `consult.finished`; a reviewer is stopped after
  `consult_timeout_ms` (default ten minutes) and at most
  `consult_max_running` (default three) run at once. `sgian mcp` starts a
  daemon only for a consultation: listing the reviewers with
  `sgian_agents` uses a running daemon or, with none, answers from the
  configuration files.
- A Claude Code reviewer for consultations (step 2). It is started in plan
  mode with `--restricted --strict-mcp-config --tools Read,Glob,Grep`, so it
  has no tool that writes or runs a command, loads no settings files, hooks
  or MCP servers, and reports its enforcement as `tool-restricted`. The
  daemon denies any approval it asks for and stops its process when its one
  turn ends. A reviewer whose CLI is not signed in fails the consultation
  with the CLI's own message.
- An Antigravity agent backend and reviewer (step 4). `antigravity` (short
  name `agy`) is a fifth agent backend beside `gemini`, which still targets
  the retired Gemini CLI: `agent new --backend antigravity`, the
  `agent_antigravity_bin` config key and `SGIAN_ANTIGRAVITY_BIN`, and an
  entry in each client's new-agent menu. As a reviewer it runs with
  per-run settings that deny every write, command, MCP call and network
  fetch, and reports its enforcement as `deny-rules`. It needs `agy` 1.5.8
  or later. The prompt is passed to `agy` as an argument, so it shows in
  the process list while a turn runs.
- Several reviewers from one call (step 5). `sgian_consult` takes
  `reviewers` in place of `reviewer` and returns a `group_id`;
  `sgian_consult_result` with that id returns every reviewer's answer side
  by side once all have finished. Each reviewer gets the same question and
  none sees another's answer; nothing is merged or ranked. A group starts
  only if every reviewer is installed and all fit under
  `consult_max_running`.
- `sgian mcp install <claude|codex|antigravity>` (step 3). It prints the
  agent's own command that registers `sgian mcp` and changes nothing;
  `--apply` runs it and writes the `sgian-consult` skill into Claude Code's,
  Codex's or Antigravity's personal skill folder. The skill tells the asking agent when a second
  opinion is worth it, how to ask without leading the reviewer, and to
  settle disagreements by checking, not by vote. The install approves no
  tool and edits no agent's settings itself. `sgian mcp skill` prints the
  skill, and `sgian ctl help` now lists the `mcp` commands.

## 0.2.0 - Unreleased

Prepared on 2026-11-23; not tagged or published. Publication remains subject
to the [release gates](docs/public-readiness.md).

### Security

- Update `url` to 2.5.9, `cookie` to 0.18.3, `rustix` to 1.1.6 and `tokio`
  to 1.53.3 for current RustSec advisories. Disable unused Nix default
  features in the PTY fork, removing the unmaintained `pin-utils` dependency.
  The remaining Chrono warning concerns an inactive optional dependency;
  its disposition is recorded in [the dependency review](docs/reviews/dependencies-0.2.0.md).
- Full-stack security hardening across the daemon, loopback HTTP server, CLI,
  native desktop clients, and CI workflows (#101):
  - Loopback HTTP (`ctl serve`) and IPC: constant-time session-key and token
    comparisons, strict `Origin`/`Host`/`Sec-Fetch-Site` CSRF checks on state
    routes, bounded header/body reads and SSE subscriber limits, pre-`hello`
    peer-UID verification on Unix sockets, and per-request credential
    revocation enforcement.
  - Process, PTY, and CLI isolation: `is_safe_cli_token` rejects `-`/`--` flag
    injection in agent `--model` and `--resume` tokens; vendored `portable-pty`
    no longer leaks `SHELL` after `env_clear()` on explicit commands; bare
    grant binaries resolve strictly against Sgian's `PATH` rather than an
    untrusted workspace's `cwd`; and Unix process-tree termination checks
    per-PID start tokens against PID reuse.
  - Filesystem, notes, and ledger confinement: `O_NOFOLLOW`/non-symlink checks
    on token, ledger, scrollback, note, and grant-key files; canonical
    repository confinement on project notes and execution grants; and bounded
    reads on `--file` inputs.
  - Native clients and CI: macOS Keychain ACL tightening and HTTP(S)-only
    terminal link handling; Windows WebView2 navigation/bridge lockdown and
    HTTPS-only `.appinstaller` validation; full commit-SHA pinning on third-party
    GitHub Actions (`azure/login`, Dependabot groups).

### Project

- Release checks now cover native manifest defaults and both lockfiles.
  A read-only `release:preflight` command reports missing signing inputs and
  release-environment protection before a candidate build is dispatched.
- Cross-client accessibility hardening (#82):
  - `apps/macos`: `TerminalSurface` enables `SwiftTerm`'s `notifyUpdateChanges`
    (previously `false`, leaving `rangeChanged` dead and `AXValue` empty),
    coalesces PTY feeds into `AXValue`, and posts
    `NSAccessibility.Notification.valueChanged` only when visible screen text
    changes; explicit VoiceOver labels on pane header controls, search bar
    buttons, lease dialog editor, agent chat composer/tool-result/permission
    cards, settings slider/profile actions, and combined sidebar `PaneRow`,
    `MachineRow`, `ProjectHeader` (including project goals), and workspace
    footer status summaries.
  - `apps/windows`: UIA `AutomationProperties.Name` and `LiveSetting` coverage
    across `MainWindow` chrome, dynamic zoom/close/workspace-switcher labels,
    symbol-free `PaneViewModel.AccessibleSummary` item bindings, programmatic
    search/commands/lease/rename/settings dialogs, `AgentChatView`, and
    `TerminalPaneView`.
  - `ui/`: `aria-label` and `role` semantics on `AgentBadge`, `LeaseBadge`,
    `UsageBadge`, `OutputBadge`, `#active-machine-badge`, `PaneTabs`
    (`aria-current`), workbench `<article class="pane">` containers,
    `PermissionCard` regions/denial inputs, and `.chat-error` live alerts.

- `docs/scripting-and-local-operation.md`: reproducible `ctl --json` scripting
  and exit-code reference (`0`, `1..=255`, `1`), generation-fenced lease
  automation, explicit separation between local daemon persistence and outbound
  provider traffic from child agent CLIs, and the `AgentBackendAdapter`
  qualification checklist.

- The README shows the macOS client and the served phone view, captured
  from a real session with two Claude Code agents.
- The Windows release job can sign through Azure Trusted Signing when no
  PFX certificate is set: it logs in with an OIDC identity, installs
  Microsoft's signtool plug-in, takes the MSIX publisher from a variable
  and signs the package after building it. The PFX path is unchanged.
  CI also runs weekly on `main`, so dependency audits surface advisories
  published between pushes instead of waiting for the next change.
- `docs/release-signing-setup.md`: a step-by-step for provisioning Apple,
  Sparkle and Linux credentials, plus either Azure Trusted Signing or a
  Windows PFX certificate.
- `scripts/package-macos-native.sh` gains a rehearsal mode
  (`SGIAN_PACKAGE_REHEARSAL=1`) that runs the bundle checks, the DMG, the
  Sparkle appcast and its verification with ad-hoc signing and no
  notarization, writing under `build/rehearsal`; the first run proved the
  pipeline end to end before any signing credential exists.

### Agents

- Execution grants end-to-end with Kranz (`docs/design/execution-grants.md`):
  Kranz's `SgianTerminalProvider` (`kranz_acp::terminal::TerminalProvider`,
  wired behind `AcpBackend::with_sgian_terminals` and automatically attached
  per run by `AcpBackend::for_mission_worker` / `MissionEngine` when
  `KRANZ_SGIAN_BIN` and `<repo>/.kranz/serve.grant.key` are present on
  uncontained `sandbox.enforce: off` host sessions) provisions/rotates
  `<repo>/.kranz/serve.grant.key` (`0600`) and routes opted-in host ACP
  `terminal/*` lifecycles through
  `sgian ctl --workspace <repo> --json grant exec|output|wait|kill|release`
  using RFC 2104 HMAC-SHA256-signed canonical JSON `ExecutionGrant`s, durable
  `grant.exec` ledger receipts, `kranz:<run>` pane leases, and fail-closed
  `CleanupReceipt` verification.
- `Codex` and `Gemini` chat-native agent backends (`src-tauri/src/agent_stream.rs`):
  `AgentBackendKind::Codex` (`codex exec --json` and `codex exec resume --json`)
  and `AgentBackendKind::Gemini` (`gemini --output-format stream-json` and
  `--resume`) join `Claude` and `Droid` across `sgian ctl new --agent --backend`,
  Tauri, `apps/macos`, and `apps/windows`, with `agent_codex_bin` /
  `agent_gemini_bin` (`SGIAN_CODEX_BIN` / `SGIAN_GEMINI_BIN`) overrides, per-turn
  stdin prompt streaming, effective `unattended` mode badges (`workspace-write`,
  `danger-full-access`, `yolo`), and interactive TUI screen classification.
- Saved remote workspaces (`machines`, #114): user-global `machines` entries
  managed via `ctl machine add|list|remove` with `0600` non-symlinked client
  token storage (plus macOS login Keychain and Windows PasswordVault lookups),
  client-owned `ssh -N -L` tunnel lifecycle with automatic tunnel-drop recovery
  (`src-tauri/src/machines.rs`, `src-tauri/src/agent_stream.rs`),
  `--machine <name>` / `-m <name>` / `SGIAN_MACHINE` and `<machine>/<pane>`
  shorthand across `sgian ctl`, and saved machine switchers across Tauri
  (`ui/`), `apps/macos`, and `apps/windows`.
- AWS SSM Session Manager remote transport (`transport: "ssm"`, part of #115):
  binary `AgentMessage` wire codec (half-swapped `MessageId` UUIDs, SHA-256
  `PayloadDigest`, `10 MiB` payload bound), deferred-ACK backpressure and EWMA
  retransmit stream engine (`SsmStreamState`), AWS KMS session encryption
  (`KMSEncryption` / `EncChallengeRequest` / `EncChallengeResponse` via
  `aws kms generate-data-key` 64-byte directional key split and `ring::aead`
  AES-256-GCM authenticated encryption across both `ipc-endpoint` discovery and
  `smux` port forwarding), `xtaci/smux` v1 multiplexing over
  `AWS-StartPortForwardingSession`, `rustls`-backed `wss://` MGS WebSocket
  client, `aws` CLI `session-manager-plugin` capture shim (no external plugin
  install required), `ClientLeaseTracker` (`Requested` / `Releasing`),
  `ResumeSession` WebSocket blip recovery with durable `session.started` /
  `session.resumed` / `session.terminated` ledger entries, and remote
  `ctl --machine <name> ledger --verify` (`src-tauri/src/ssm.rs`).
- Windows daemon as a remote target (#116): opt-in `127.0.0.1` loopback TCP IPC
  listener (`remote_loopback_port` in `config.json` and `--listen-loopback <PORT>`,
  recording `daemon.loopback_port` and `ipc-endpoint.loopback_port`), mandatory
  per-client `client_token` enforcement on loopback TCP connections,
  `"tcp_loopback"` client transport in Rust and `Sgian.Protocol`, and headless
  Windows Task Scheduler S4U / Session 0 ConPTY operational guidance
  (`docs/scripting-and-local-operation.md`).
- Agent-to-agent steering refinements and saved-machine design
  (`docs/design/agent-steering-and-machines.md`, #117): `ctl lines <PANE>`
  gains `-n N` / `--last N` (`scrollback_lines { last }`) to tail scrubbed
  scrollback without pre-querying total line counts, and `ctl wait <PANE>`
  gains `--attention <working|needs_input|idle[,...]>` (`WaitCondition::Attention`)
  across both PTY-hosted agents and native `agent` panes.
- Execution grant `CleanupReceipt` and signal alignment (`src-tauri/src/grants.rs`,
  `docs/design/execution-grants.md`): `grant_output`, `grant_wait`, `grant_kill`,
  and `grant_release` now emit `exit_status: { exit_code, signal }` satisfying
  `kranz-acp`'s strict XOR invariant, and `grant_kill` / `grant_release` bound-wait
  for PTY process-tree reap and scrollback drain (`descendants_reaped`,
  `output_drained`, `released`).
- Upgraded `vt100` from `0.16.2` to `0.18.1` (`NonZeroU16` screen dimensions).

- Shared context notes for a project (`docs/design/shared-context-notes.md`,
  step 1). `ctl project note add NAME --title TEXT` writes a short Markdown
  file under `<repo>/.sgian/projects/NAME/notes/` with the writer, the pane
  and the time in its front matter; `ctl project notes NAME` prints every
  note newest first as one bounded document; `ctl project note rm` removes
  one. The author is the connection's credential holder, never a declared
  name, and every write goes into the project's own ledger with the file's
  hash, which `project ledger` merges and `project dossier` carries beside
  the notes themselves. Bodies are scrubbed on read as agent output is, and
  a note that hid text is marked; a file written outside the daemon is
  listed with evidence `file`. One note is at most 16 KiB, a project's
  notes at most 1 MiB and 256 files. The notes root is confined: a
  relative `repo` is taken from the workspace, and a `repo` that is not
  the workspace and has no `.git` is refused, since `repo` is free text
  any write-scoped client can set and notes are the first thing the
  daemon writes under it. An unreadable notes directory no longer fails
  the whole dossier, and `ctl project note add --file` stops reading at
  the cap. Subscribers receive `project_notes_changed {project, file,
  hash?}` when a note is written, changed or removed, from the daemon's own
  writes at once and from a file watch over each root's `.sgian/projects`
  tree for edits made outside it; the event carries the hash, never the
  contents. Step 4 adds the opt-in per-project prompt line (`notify_notes`,
  off by default, toggled via `ctl project new --notify-notes` or
  `ctl project set NAME --notify-notes|--no-notify-notes`): when a note's
  content hash changes, live unleased member panes other than the authoring
  pane receive `[sgian] project notes changed: <file>` (never note contents)
  and record `note.notified` (`"by": "sgian"`) in their ledger.
- Execution grants (`docs/design/execution-grants.md`, `src-tauri/src/grants.rs`):
  `grant_exec`, `grant_output`, `grant_wait`, `grant_kill`, and `grant_release`
  (plus `ctl grant exec|output|wait|kill|release`) verify RFC 2104 HMAC-SHA256
  grants against `<repo>/.kranz/serve.grant.key` (`0600`), confine canonical
  `cwd` inside the bound repository, execute `argv` verbatim in a PTY with
  strict `env_allow` filtering under a `kranz:<run>` keyboard lease, reject
  replays in an expiry-pruned set, and record durable `grant.exec` /
  `grant.refused` ledger receipts.
- Provider wire dispatch for chat-native agent panes (`Claude` stream-json and
  `Droid` stream-jsonrpc) is consolidated behind `AgentBackendAdapter` in
  `src-tauri/src/agent_stream.rs`.
- Agent panes get the output guard. No emulator stands between an agent
  and the person in a chat pane, so the daemon now scrubs every string in a
  normalized agent event before it is logged or shown: terminal escape
  sequences and control characters are dropped (colour codes in a tool's
  output silently), and SGR 8 conceal, OSC 52 clipboard writes, mismatched
  OSC 8 links and opaque string controls count exactly as in a shell pane.
  A new `invisible` counter covers the bidi overrides and isolates, the
  zero-width space and word joiner, and a byte-order mark inside text, the
  "Trojan Source" set that can reorder or hide what a person reads or
  approves; those characters are removed from the text. The badge, the
  `output.suspicious` ledger record and `ctl agent` show the counts; all
  three clients name the new counter. An event that had something removed
  carries `scrubbed` with the counts; a streamed `text_delta` that ends
  inside an escape sequence is joined with the next before scrubbing, so
  nothing leaks as text; and a string control ended by the C1 terminator
  no longer swallows the text after it, in shell panes too.

### Clients

- Shared context notes on the board. The macOS sidebar, the Windows sidebar
  and the web overview show each project's notes beside it: a summary ("2
  notes · 1 hid text") and the newest few as one line each with the title,
  the writer (or `file` for a note written outside the daemon), the date and
  ⚠ when the output guard removed hidden text. The list is re-read when the
  daemon announces a change; note bodies never reach the board.

### Fixes

- macOS agent messages remain readable in narrow splits; the fixed user-message
  gutter no longer consumes the entire available text width.
- macOS terminal search resets when switching workspaces, panes or queries,
  preventing stale match counts and search state from carrying over.
- The vendored `portable-pty` fork drops its serial-port module and with it
  the `serial` crate, unmaintained since 2017; Sgian never opened serial
  ports. `.cargo/audit.toml` records the two advisories that remain
  accepted on purpose, each with its reason and removal condition.
  Unignored vulnerabilities fail CI; informational warnings remain visible
  for review and do not fail cargo-audit by default.
- `ctl send` treats a real line feed in the text as Enter, like the `\n`
  escape, so `sgian ctl send pane $'text\n'` submits to a shell and to a
  full-screen agent input alike; `--lf` and `--raw` still send it as given.
- Panes the native clients did not place themselves (created by `ctl`,
  Kranz or another client) share the width evenly instead of each new one
  taking half and squeezing those before it.
- Windows: an agent profile chosen from the command palette opens an agent
  pane instead of failing; the empty state follows the connection status
  and offers Choose workspace when a workspace is missing; the output
  badge keeps its "first seen" text across a refresh; a stale workspace
  picked while connected no longer shows "Connection failed"; a launch
  from the Start menu opens the user profile rather than the system
  directory; and the unattended flag is derived for an older daemon's
  snapshot as it already was for its events.

## 0.1.0 - 2026-09-30

The first public release, published as source: build it from the `v0.1.0`
tag with the three commands in the README. Signed and notarized installers
with automatic updates follow in a later release, once the signing
credentials exist and an installed update has been exercised on each
platform. Everything below is new relative to the private prototype that
preceded it.

### Fixes

- Saving Settings no longer resets `lease_policy`, `identity`, the agent
  probe interval or the Kranz binary path: `get_config` returns them and
  `write_config` keeps any key the payload omits, replacing only what it
  carries (#32).
- Agent profiles added from the macOS and Windows Settings now save; both
  forms wrote `backend` and `model` where the daemon expects
  `agent_backend` and `agent_model` (#31).
- The web client's Settings form cannot be saved before the configuration
  has loaded, and an edit made while it loads no longer leaves the other
  fields empty (#33).

- Windows agent panes join a kill-on-close job before their code runs; closing,
  restarting or discarding a pending pane terminates its child process tree.
  A failed job assignment refuses the launch.
- Workspace startup checks the previous cwd marker before replacing it and
  refuses corrupt workspace state with no usable marker.
- Revoking a client credential also closes subscriptions still being registered;
  regression checks require connection closure rather than accepting a timeout.

### Clients

- Native macOS (SwiftUI/SwiftTerm) and Windows (WinUI 3) clients beside the
  Tauri Linux client: split workspaces, settings, platform update
  integration and a signed release pipeline (#13).
- A session overview that groups panes by project with an attention roll-up
  per heading (needs input, working, unattended, keyboard holders, output
  warnings) in all three clients, following a `projects_changed` event.
  Output-guard hits show as an amber badge on the pane tab and header; the
  macOS sidebar marks them with an eye-slash icon.
- Per-pane usage beside every pane: the agent's model, context fill and
  rate-limit windows from `ctl statusline`, amber past 80%, with the
  freshest limit line under each project heading.
- Keyboard lease UI: a holder badge, a read-only notice when typing is
  refused, `Ctrl/Cmd+Shift+T` to take a pane and `Ctrl/Cmd+Shift+L` to
  release it with a note (#15).
- Windows and the web client: a saved workspace that no longer exists is
  forgotten at launch in favour of the most recent one that does and the
  empty state offers a Choose workspace button (Windows); every terminal is
  a named group for assistive technology labelled by pane title, with
  xterm's screen-reader mode as a per-client preference (Settings on
  Windows, the command palette in the web client) because it costs on heavy
  output; the output badge names the first opaque string seen; and both
  derive the unattended flag from the mode for an older daemon.
- macOS: a saved workspace path that no longer exists is forgotten at
  launch in favour of the most recent one that does, and the empty state
  offers Choose Workspace instead of a dead spinner; the terminal is a text
  area to accessibility clients, labelled by pane title, with the visible
  screen as its value.
- Client credentials stored per workspace in the macOS login Keychain or
  the Windows credential vault behind Settings → Identity, with a Forget
  button; `SGIAN_CLIENT_TOKEN` overrides when set. A scope refusal shows as
  the read-only notice.
- `ctl serve [--port N] [--allow-write]`: the web client on a loopback port
  for a phone or laptop over an SSH tunnel. Read-only by default, acts as
  the process's credential, never allows admin, embeds its assets, checks
  the Host header, requires a per-run session key (once in the URL, then a
  cookie) and refuses beyond 64 open connections. The page lands on the
  overview and stacks it as cards at phone width.

### Agents

- Official agent signals: `claude agents --json` polled and mapped to panes
  through the process tree, outranking screen scraping while fresh; a
  finished session clears the badge (#15).
- `ctl hook`: the command a Claude Code hook runs. It finds the pane that
  owns the calling process and sets its badge from the hook (Notification →
  needs input, `UserPromptSubmit`/`PreToolUse` → working, `Stop` → idle)
  with evidence `hook`; Notifications are ledgered as `hook.received`. The
  README carries the settings snippet.
- `ctl statusline [--exec CMD]`: the command Claude Code's status line runs.
  It records the session's model, context fill and rate-limit windows
  against the owning pane, then prints your own status line or a compact
  default; `agent_usage` snapshot map and event.
- Unattended-mode badge: the permission mode read off the agent's screen
  (`auto`, `bypass`, `accept-edits`, `plan`) or an agent pane's configured
  mode, flagged `unattended` in every client, in `ctl agent` and in the
  ledger (#17).
- Output guard: per-pane counts of SGR 8 conceal, OSC 52 clipboard writes,
  mismatched OSC 8 hyperlinks, DCS/APC/PM/SOS strings and raw C1 controls,
  ledgered and shown as `HIDDEN-OUTPUT` in `ctl agent` (#21). Terminal
  capability traffic (a terminal's XTVERSION, DECRQSS and XTGETTCAP replies
  echoed before an application goes raw, the queries themselves, and the
  kitty graphics support query) is not counted, so an agent's startup no
  longer trips the badge; the `output.suspicious` record and the
  `output_warning` event name the first opaque string that did count.
- `agent_state` events always carry `unattended`, so a live permission-mode
  transition shows the unattended shield in the native clients without
  waiting for a reattach; the macOS client also derives it from `mode` for
  an older daemon.

### Identity and keyboard leases

- Per-client identity: `ctl identity issue|list|revoke` and `ctl whoami`.
  Credentials carry `read`/`write`/`admin` scopes and fix the holder the
  daemon attributes input and leases to; `client_token` on the hello lets
  a second machine connect over an SSH-forwarded socket without the
  workspace token; `identity: required` makes every write need a
  credential; connections from another uid are dropped.
- Keyboard leases: one holder per pane, `lease_policy` open or required, a
  mandatory hand-back note, per-lease generations that refuse a previous
  holder's late command as stale, and `ctl lease` / `ctl send --as`
  (#15, #22). Agent prompts, approvals and interrupts honour the lease for
  a credentialed connection.
- Revoking a credential cuts its live connections at their next request,
  refuses new subscriptions and ends the event streams it opened.
- Kranz worker runs identify themselves with their own `kranz:<run-id>`
  write credential, issued and revoked by Kranz around each session, so a
  run's panes, leases and ledger records name the run rather than the
  operator.

### Ledger and projects

- A hash-chained, fsynced per-pane ledger (`ledger/<pane>.jsonl`) recording
  lease handovers, attention and permission-mode transitions, pane exits
  with the agent's state at exit, project membership, Kranz mirroring,
  hook notifications and output-guard hits; `ctl ledger --verify` names
  the first broken line (#15, #17, #20, #21).
- Projects: named pane groups with an attention roll-up and the members'
  ledgers merged in time order; `ctl project …`, `ctl new --project` (#20).
- `ctl project dossier NAME [--lines N] [--out FILE]`: one JSON document per
  project (roll-up, each pane's state, the verified ledger, the last N
  scrollback lines with citable numbers) for a reviewer or a Kranz gate.
- Kranz-bound panes: `kranz run` under a pane binds it to its mission,
  `kranz status --json` drives the badge, released notes are mirrored with
  `kranz msg`; `ctl kranz bind|unbind|status` (#15).
- `ctl search` and `ctl lines` over a pane's scrollback with control
  sequences stripped, for citing exact output lines (#19), and
  `ctl agent --watch --json` streaming agent-state, lease and pane-end
  transitions (#15).

### Daemon

- Closing a pane, or the daemon exiting, terminates the pane's whole
  process tree, found without forking (libproc on macOS, /proc on Linux)
  and held in a kill-on-close Job Object on Windows (#15).
- Pane spawns drop Claude Code's child-session markers inherited from the
  daemon's environment; a config reload updates the scrub list profiled
  panes restart with (#15).
- The workspace-key collision guard survives a corrupt `workspace.json`
  via a `workspace.cwd` marker; the daemon socket is created under an
  owner-only umask; the pane input queue is capped at 8 MiB of unwritten
  bytes; IPC line writes are a single syscall and transient `openpty`
  failures are retried briefly (#15).
- An output-flood regression test with a measured throughput baseline (#18).

### Security

- Trust-boundary hardening across the daemon, native bridges and release
  automation (#11); vitest 5.0.0 for GHSA-82fw-gwwq-j7x9 and rustls
  0.23.45 for RUSTSEC-2026-0285 (#15).
- Trust-surface review (`docs/trust-surface-review-2026-09-19.md`): hook
  and status-line reports need `write` from a credential, the legacy
  `write_to_pane` request is bound to the credential's holder, ledgered
  hook strings and status-line names are bounded, `ctl hook` and
  `ctl statusline` cap stdin at 1 MiB, and `clients.json` is rewritten at
  most once a minute.
- Full-repo review (`docs/review-2026-09-20.md`): all fourteen findings
  closed, including the served view's session key, lease enforcement for
  credentialed agent control, a peer uid that cannot be read being refused
  on macOS and Linux, and the web client dropping state for panes that
  vanish on resync.

### Project

- `CONTRIBUTING.md`, issue and pull-request templates, and a README that
  opens with what Sgian is, how to install it and a first five minutes.
